//! Opt-in, read-only previews for a small set of risky shell commands.
//!
//! This module does not execute the command being previewed. It parses a
//! deliberately conservative subset of shell command lines and inspects the
//! filesystem or Git repository to describe what the command would affect.
//! Unsupported quoting, expansion, shell syntax, and dynamic constructs are
//! reported as [`PreviewAnalysis::Unsupported`] instead of being guessed.
//!
//! Previews are advisory. The shell still runs the original command unchanged,
//! so aliases, shell functions, races after confirmation, and unsupported
//! commands can do more than the preview shows.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

/// Maximum number of targets rendered for one preview.
pub const MAX_PREVIEW_TARGETS: usize = 200;
/// Maximum entries inspected while estimating a recursive delete scope.
pub const MAX_SCOPE_ENTRIES: usize = 10_000;
/// Maximum lines included from a Git diff or file list.
const MAX_DETAIL_LINES: usize = 160;
/// Maximum bytes included from a Git diff.
const MAX_DETAIL_BYTES: usize = 16_384;

/// Advisory text shown on every preview card and in rendered output.
pub const ADVISORY: &str =
    "Advisory preview only: the original command is executed unchanged and may affect more than shown.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    Remove,
    FindDelete,
    GitCheckout,
    GitRestore,
}

impl PreviewKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Remove => "rm",
            Self::FindDelete => "find -delete",
            Self::GitCheckout => "git checkout/switch",
            Self::GitRestore => "git restore",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    File,
    Directory,
    Symlink,
    Missing,
    Other,
}

impl TargetKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
            Self::Symlink => "symlink",
            Self::Missing => "missing",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScopeEstimate {
    pub files: usize,
    pub dirs: usize,
    pub entries: usize,
    pub bytes: u64,
    pub truncated: bool,
}

impl ScopeEstimate {
    pub fn label(self) -> String {
        let mut text = format!(
            "{} entr{} ({} file{}, {} dir{}, {} bytes)",
            self.entries,
            if self.entries == 1 { "y" } else { "ies" },
            self.files,
            if self.files == 1 { "" } else { "s" },
            self.dirs,
            if self.dirs == 1 { "" } else { "s" },
            self.bytes
        );
        if self.truncated {
            text.push_str(" [truncated]");
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewTarget {
    pub path: PathBuf,
    pub kind: TargetKind,
    pub exists: bool,
    pub scope: Option<ScopeEstimate>,
    pub note: Option<String>,
}

impl PreviewTarget {
    /// Shell-quoted display form. Control characters are escaped so a file
    /// name cannot inject terminal control sequences into the preview card.
    pub fn quoted(&self) -> String {
        quote_path(&self.path)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandPreview {
    pub command: String,
    pub cwd: PathBuf,
    pub kind: PreviewKind,
    pub summary: String,
    pub targets: Vec<PreviewTarget>,
    /// Total number of targets found, which may exceed `targets.len()` when
    /// the display list was capped.
    pub target_count: usize,
    pub details: Vec<String>,
    pub warnings: Vec<String>,
    pub fingerprint: String,
    snapshot: Vec<String>,
}

impl CommandPreview {
    /// Text form used by tests, logs, and any non-GUI surface.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("Command: {}\n", self.command));
        out.push_str(&format!("Directory: {}\n", quote_path(&self.cwd)));
        out.push_str(&format!("Kind: {}\n", self.kind.label()));
        out.push_str(&format!("Summary: {}\n", self.summary));
        if !self.targets.is_empty() {
            out.push_str(&format!(
                "Targets ({} of {}):\n",
                self.targets.len(),
                self.target_count
            ));
            for target in &self.targets {
                out.push_str(&format!(
                    "  - {} [{}]",
                    target.quoted(),
                    target.kind.label()
                ));
                if let Some(scope) = target.scope {
                    out.push_str(&format!(": {}", scope.label()));
                }
                if let Some(note) = &target.note {
                    out.push_str(&format!(" — {note}"));
                }
                out.push('\n');
            }
        }
        if !self.details.is_empty() {
            out.push_str("Details:\n");
            for line in &self.details {
                out.push_str(line);
                out.push('\n');
            }
        }
        if !self.warnings.is_empty() {
            out.push_str("Warnings:\n");
            for warning in &self.warnings {
                out.push_str(&format!("  - {warning}\n"));
            }
        }
        out.push_str(ADVISORY);
        out.push('\n');
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewAnalysis {
    /// The command is outside the supported risky set; run it normally.
    NotApplicable,
    /// A read-only analysis of the exact command is available.
    Ready(CommandPreview),
    /// The command is risky but uses syntax or state this preview refuses to
    /// guess about. Confirming still runs the unchanged command.
    Unsupported {
        command: String,
        cwd: PathBuf,
        reason: String,
    },
}

impl PreviewAnalysis {
    pub fn is_applicable(&self) -> bool {
        !matches!(self, Self::NotApplicable)
    }

    pub fn render(&self) -> String {
        match self {
            Self::NotApplicable => String::new(),
            Self::Ready(preview) => preview.render(),
            Self::Unsupported {
                command,
                cwd,
                reason,
            } => format!(
                "Command: {}\nDirectory: {}\nPreview refused: {}\n{}",
                command,
                quote_path(cwd),
                reason,
                ADVISORY
            ),
        }
    }
}

/// Whether the command line contains a previewed command in any chained
/// segment. Each segment's program and subcommand/tests are inspected so
/// benign pipelines such as `git log | head` or read-only `find` pipelines are
/// not refused, while a risky command hidden behind chaining or escaping is
/// still refused instead of executed without confirmation.
pub fn mentions_risky_command(command: &str) -> bool {
    command_segments(command)
        .iter()
        .any(|segment| segment_is_risky(segment))
}

/// Splits a command line into simple-command candidates at shell control
/// operators outside quotes, and at command substitutions inside double
/// quotes. This is lexical only; each candidate is either parsed strictly or
/// inspected conservatively.
fn command_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                }
                current.push(ch);
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                    current.push(ch);
                } else if ch == '`' || (ch == '$' && chars.peek() == Some(&'(')) {
                    // Command substitution inside double quotes still executes.
                    segments.push(std::mem::take(&mut current));
                    current.push(ch);
                } else {
                    current.push(ch);
                }
            }
            Some(_) => unreachable!(),
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    current.push(ch);
                }
                '`' | ';' | '|' | '&' | '\n' | '\r' | '(' | ')' | '{' | '}' => {
                    segments.push(std::mem::take(&mut current));
                }
                _ => current.push(ch),
            },
        }
    }
    segments.push(current);
    segments
}

fn is_find_risky_token(token: &str) -> bool {
    matches!(token, "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir")
}

fn parsed_invocation_is_risky(program: &str, args: &[String]) -> bool {
    match program_base(program) {
        "rm" => true,
        "find" => args.iter().any(|arg| is_find_risky_token(arg)),
        "git" => match args.first().map(String::as_str) {
            Some("checkout" | "switch" | "restore") => true,
            // Global options before the subcommand are refused by analysis;
            // still detect the risky subcommand after them.
            Some(first) if first.starts_with('-') => args
                .iter()
                .any(|arg| matches!(arg.as_str(), "checkout" | "switch" | "restore")),
            _ => false,
        },
        _ => false,
    }
}

fn is_shell_keyword(word: &str) -> bool {
    matches!(
        word,
        "!" | "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "time"
    )
}

fn segment_is_risky(segment: &str) -> bool {
    if let Ok(parsed) = parse_simple_command(segment) {
        if parsed_invocation_is_risky(&parsed.program, &parsed.args) {
            return true;
        }
        if is_shell_keyword(&parsed.program) {
            return parsed
                .args
                .iter()
                .any(|arg| matches!(program_base(arg), "rm" | "find" | "git"));
        }
        return false;
    }
    // Shell syntax or escapes make strict parsing fail. Inspect every word
    // conservatively so chained, escaped, or substituted risky invocations
    // (including inside double-quoted command substitutions) are refused.
    let words: Vec<String> = segment
        .split(|ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    ';' | '&' | '|' | '<' | '>' | '(' | ')' | '{' | '}' | '`' | '$' | '\'' | '"'
                )
        })
        .map(|token| token.replace('\\', ""))
        .filter(|token| !token.is_empty())
        .collect();
    words
        .iter()
        .enumerate()
        .any(|(index, token)| match program_base(token) {
            "rm" => true,
            "find" => words[index + 1..]
                .iter()
                .any(|token| is_find_risky_token(token)),
            "git" => words[index + 1..]
                .iter()
                .any(|token| matches!(token.as_str(), "checkout" | "switch" | "restore")),
            _ => false,
        })
}

/// Analyzes a shell command without executing it.
pub fn analyze(command: &str, cwd: &Path) -> PreviewAnalysis {
    let trimmed = command.trim();
    if trimmed.is_empty() || !mentions_risky_command(trimmed) {
        return PreviewAnalysis::NotApplicable;
    }
    let parsed = match parse_simple_command(trimmed) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return PreviewAnalysis::Unsupported {
                command: command.to_owned(),
                cwd: cwd.to_path_buf(),
                reason,
            }
        }
    };
    let base = program_base(&parsed.program);
    let result = match base {
        "rm" => analyze_rm(trimmed, cwd, &parsed.args),
        "find" => analyze_find(trimmed, cwd, &parsed.args),
        "git" => analyze_git(trimmed, cwd, &parsed.args),
        _ if is_shell_keyword(base) => Err(format!(
            "shell keyword or prefix {:?} is not previewed",
            base
        )),
        _ => return PreviewAnalysis::NotApplicable,
    };
    match result {
        Ok(Some(preview)) => PreviewAnalysis::Ready(preview),
        Ok(None) => PreviewAnalysis::NotApplicable,
        Err(reason) => PreviewAnalysis::Unsupported {
            command: command.to_owned(),
            cwd: cwd.to_path_buf(),
            reason,
        },
    }
}

/// Re-runs the analysis and fails when the filesystem or repository state no
/// longer matches the preview the user saw.
pub fn revalidate(preview: &CommandPreview) -> Result<(), String> {
    match analyze(&preview.command, &preview.cwd) {
        PreviewAnalysis::Ready(fresh) if fresh.fingerprint == preview.fingerprint => Ok(()),
        PreviewAnalysis::Ready(_) => Err(
            "The files or repository changed since this preview; review the refreshed preview."
                .to_owned(),
        ),
        PreviewAnalysis::Unsupported { reason, .. } => {
            Err(format!("The command can no longer be previewed: {reason}"))
        }
        PreviewAnalysis::NotApplicable => {
            Err("The command is no longer eligible for preview.".to_owned())
        }
    }
}

/// Quotes one shell word for display. Simple safe words stay unquoted.
pub fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(
                    ch,
                    '_' | '-' | '.' | '/' | ':' | '@' | '+' | '%' | '=' | ','
                )
        })
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// Escapes control characters and shell-quotes a path for display.
pub fn quote_path(path: &Path) -> String {
    quote_os_str(path.as_os_str())
}

fn quote_os_str(value: &OsStr) -> String {
    let text = value.to_string_lossy();
    let mut cleaned = String::new();
    for ch in text.chars() {
        if ch.is_control() {
            cleaned.push_str(&ch.escape_default().to_string());
        } else {
            cleaned.push(ch);
        }
    }
    shell_quote(&cleaned)
}

fn program_base(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

struct ParsedCommand {
    program: String,
    args: Vec<String>,
}

/// Conservative shell word splitter. It accepts literal unquoted words,
/// single-quoted literals, and double-quoted literals with no expansion or
/// escapes. Everything else is refused instead of being interpreted.
fn parse_simple_command(command: &str) -> Result<ParsedCommand, String> {
    if command.chars().any(|ch| ch.is_control() && ch != '\t') {
        return Err("control characters and newlines are not previewed".to_owned());
    }
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut word_started = false;
    let mut quote: Option<char> = None;
    for ch in command.chars() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    word.push(ch);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if matches!(ch, '$' | '`' | '\\') {
                    return Err(format!(
                        "expansion or escaping inside double quotes is not previewed ({ch:?})"
                    ));
                } else {
                    word.push(ch);
                }
            }
            Some(_) => unreachable!(),
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    word_started = true;
                }
                '\t' | ' ' => {
                    if word_started {
                        if word.is_empty() {
                            return Err("empty quoted arguments are not previewed".to_owned());
                        }
                        words.push(std::mem::take(&mut word));
                        word_started = false;
                    }
                }
                '\\' => {
                    return Err("backslash escaping is not previewed".to_owned());
                }
                ';' | '&' | '|' | '<' | '>' | '(' | ')' | '{' | '}' | '$' | '`' | '*' | '?'
                | '[' | ']' | '~' | '!' | '#' => {
                    return Err(format!(
                        "shell syntax or expansion {:?} is not previewed",
                        ch
                    ));
                }
                other => {
                    word.push(other);
                    word_started = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err("unterminated quote is not previewed".to_owned());
    }
    if word_started {
        if word.is_empty() {
            return Err("empty quoted arguments are not previewed".to_owned());
        }
        words.push(word);
    }
    let program = words
        .first()
        .cloned()
        .ok_or_else(|| "empty command".to_owned())?;
    // The first element is the program itself, not an argument.
    let args = words.into_iter().skip(1).collect();
    Ok(ParsedCommand { program, args })
}

fn resolve_path(cwd: &Path, raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() {
        return Err("empty paths are not previewed".to_owned());
    }
    let path = Path::new(raw);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!(
            "path {:?} contains '..'; parent-directory paths are not previewed",
            raw
        ));
    }
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    Ok(lexical_normalize(&joined))
}

/// A trailing `/` or `/.` (including repeated forms such as `link/./`) makes
/// the real command dereference a final-component symlink and act inside its
/// target, while lexical normalization would collapse the path back to the
/// symlink itself and hide that scope. Refuse those spellings when the
/// resolved final component is a symlink.
fn trailing_syntax_dereferences_symlink(raw: &str, resolved: &Path) -> bool {
    (raw.ends_with('/') || raw.ends_with("/."))
        && std::fs::symlink_metadata(resolved).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn probe_target(path: &Path, recursive_scope: bool) -> PreviewTarget {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) => {
            let kind = if err.kind() == std::io::ErrorKind::NotFound {
                TargetKind::Missing
            } else {
                TargetKind::Other
            };
            return PreviewTarget {
                path: path.to_path_buf(),
                kind,
                exists: false,
                scope: None,
                note: Some(if kind == TargetKind::Missing {
                    "does not exist".to_owned()
                } else {
                    format!("unavailable: {err}")
                }),
            };
        }
    };
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        TargetKind::Symlink
    } else if file_type.is_dir() {
        TargetKind::Directory
    } else if file_type.is_file() {
        TargetKind::File
    } else {
        TargetKind::Other
    };
    let scope = if kind == TargetKind::Directory && recursive_scope {
        Some(scan_scope(path))
    } else {
        None
    };
    PreviewTarget {
        path: path.to_path_buf(),
        kind,
        exists: true,
        scope,
        note: None,
    }
}

fn metadata_snapshot(path: &Path, relative: &Path) -> String {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            let file_type = metadata.file_type();
            let kind = if file_type.is_symlink() {
                "l"
            } else if file_type.is_dir() {
                "d"
            } else if file_type.is_file() {
                "f"
            } else {
                "o"
            };
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let link = if file_type.is_symlink() {
                std::fs::read_link(path)
                    .map(|target| quote_path(&target))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            format!(
                "{} {} {} {} {} {}",
                quote_path(relative),
                kind,
                metadata.len(),
                modified,
                link,
                target_inode(&metadata)
            )
        }
        Err(err) => format!("{} missing {:?}", quote_path(relative), err.kind()),
    }
}

#[cfg(unix)]
fn target_inode(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{}:{}", metadata.dev(), metadata.ino())
}

#[cfg(not(unix))]
fn target_inode(_metadata: &std::fs::Metadata) -> String {
    String::new()
}

fn scan_scope(root: &Path) -> ScopeEstimate {
    let mut estimate = ScopeEstimate::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        children.sort();
        // Reverse so the stack visits children in sorted order.
        for child in children.into_iter().rev() {
            if estimate.entries >= MAX_SCOPE_ENTRIES {
                estimate.truncated = true;
                return estimate;
            }
            let metadata = match std::fs::symlink_metadata(&child) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            estimate.entries += 1;
            let file_type = metadata.file_type();
            if file_type.is_dir() {
                estimate.dirs += 1;
                stack.push(child);
            } else if file_type.is_file() {
                estimate.files += 1;
                estimate.bytes = estimate.bytes.saturating_add(metadata.len());
            } else if file_type.is_symlink() {
                // Symlinks are removed as links, never followed while counting.
            }
        }
    }
    estimate
}

fn collect_snapshot(path: &Path, relative: &Path, out: &mut Vec<String>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    out.push(metadata_snapshot(path, relative));
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return,
    };
    if !metadata.file_type().is_dir() {
        return;
    }
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    let mut children: Vec<(String, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            Some((
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            ))
        })
        .collect();
    children.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, child) in children {
        if out.len() >= limit {
            if out.len() == limit {
                out.push(format!("... snapshot truncated at {limit} entries"));
            }
            break;
        }
        collect_snapshot(&child, &relative.join(name), out, limit);
    }
}

struct Fingerprint(u64);

impl Fingerprint {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn field(&mut self, text: &str) {
        self.update(&(text.len() as u64).to_le_bytes());
        self.update(text.as_bytes());
    }

    fn finish(self) -> String {
        format!("{:016x}", self.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn preview_fingerprint(
    command: &str,
    cwd: &Path,
    kind: PreviewKind,
    summary: &str,
    targets: &[PreviewTarget],
    target_count: usize,
    details: &[String],
    warnings: &[String],
    snapshot: &[String],
) -> String {
    let mut fp = Fingerprint::new();
    fp.field(command);
    fp.field(&cwd.to_string_lossy());
    fp.field(kind.label());
    fp.field(summary);
    fp.field(&target_count.to_string());
    for target in targets {
        fp.field(&target.path.to_string_lossy());
        fp.field(target.kind.label());
        fp.field(if target.exists { "1" } else { "0" });
        if let Some(scope) = target.scope {
            fp.field(&format!(
                "{}:{}:{}:{}:{}",
                scope.files, scope.dirs, scope.entries, scope.bytes, scope.truncated
            ));
        }
        fp.field(target.note.as_deref().unwrap_or(""));
    }
    for line in details {
        fp.field(line);
    }
    for warning in warnings {
        fp.field(warning);
    }
    for line in snapshot {
        fp.field(line);
    }
    fp.finish()
}

fn analyze_rm(
    command: &str,
    cwd: &Path,
    args: &[String],
) -> Result<Option<CommandPreview>, String> {
    let mut recursive = false;
    let mut force = false;
    let mut interactive = false;
    let mut remove_empty_dirs = false;
    let mut paths: Vec<String> = Vec::new();
    let mut options_done = false;
    for arg in args {
        if !options_done && arg == "--" {
            options_done = true;
            continue;
        }
        if !options_done && arg.starts_with("--") {
            match arg.as_str() {
                "--recursive" => recursive = true,
                "--force" => force = true,
                "--interactive" | "--interactive=once" | "--interactive=always" => {
                    interactive = true
                }
                "--dir" => remove_empty_dirs = true,
                "--verbose" | "--one-file-system" => {}
                other => {
                    return Err(format!("rm option {:?} is not supported by preview", other));
                }
            }
            continue;
        }
        if !options_done && arg.starts_with('-') && arg.len() > 1 {
            for flag in arg[1..].chars() {
                match flag {
                    'r' | 'R' => recursive = true,
                    'f' => force = true,
                    'i' | 'I' => interactive = true,
                    'd' => remove_empty_dirs = true,
                    'v' => {}
                    other => {
                        return Err(format!("rm flag '-{other}' is not supported by preview"));
                    }
                }
            }
            continue;
        }
        paths.push(arg.clone());
    }
    if paths.is_empty() {
        return Err("rm requires at least one explicit path".to_owned());
    }

    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();
    let mut snapshot = Vec::new();
    let mut warnings = Vec::new();
    if interactive {
        warnings.push("interactive rm may still prompt before each removal".to_owned());
    }
    if force {
        warnings.push("--force ignores missing paths and can hide permission errors".to_owned());
    }
    if paths.iter().any(|path| path == "/" || path == "/*") {
        warnings.push("target includes the filesystem root".to_owned());
    }
    for raw in &paths {
        let path = resolve_path(cwd, raw)?;
        if trailing_syntax_dereferences_symlink(raw, &path) {
            return Err(format!(
                "path {:?} dereferences a symlink; not previewed",
                raw
            ));
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        let is_root = path.parent().is_none();
        if is_root {
            warnings.push(format!("{} is the filesystem root", quote_path(&path)));
        }
        // Never recurse through the entire filesystem from the UI thread for a
        // root target; the exact target is already known.
        let target = probe_target(&path, recursive && !is_root);
        if target.kind == TargetKind::Directory && !recursive && !remove_empty_dirs {
            warnings.push(format!(
                "{} is a directory; rm without -r will fail on it",
                target.quoted()
            ));
        }
        if target.kind == TargetKind::Missing && !force {
            warnings.push(format!(
                "{} does not exist; rm will report an error",
                target.quoted()
            ));
        }
        if is_root {
            snapshot.push(metadata_snapshot(&path, &path));
        } else {
            collect_snapshot(&path, Path::new(raw), &mut snapshot, MAX_SCOPE_ENTRIES);
        }
        targets.push(target);
    }
    let target_count = targets.len();
    if targets.len() > MAX_PREVIEW_TARGETS {
        targets.truncate(MAX_PREVIEW_TARGETS);
        warnings.push(format!(
            "only the first {MAX_PREVIEW_TARGETS} targets are shown"
        ));
    }
    let summary = format!(
        "rm would remove {} target{} ({})",
        target_count,
        if target_count == 1 { "" } else { "s" },
        if recursive {
            "recursive"
        } else {
            "non-recursive"
        }
    );
    let details = Vec::new();
    let fingerprint = preview_fingerprint(
        command,
        cwd,
        PreviewKind::Remove,
        &summary,
        &targets,
        target_count,
        &details,
        &warnings,
        &snapshot,
    );
    Ok(Some(CommandPreview {
        command: command.to_owned(),
        cwd: cwd.to_path_buf(),
        kind: PreviewKind::Remove,
        summary,
        targets,
        target_count,
        details,
        warnings,
        fingerprint,
        snapshot,
    }))
}

struct FindSpec {
    name_patterns: Vec<(String, bool)>,
    types: Vec<char>,
    min_depth: usize,
    max_depth: Option<usize>,
    delete: bool,
}

fn analyze_find(
    command: &str,
    cwd: &Path,
    args: &[String],
) -> Result<Option<CommandPreview>, String> {
    if args.is_empty() {
        return Ok(None);
    }
    // Read-only find invocations are not risky and do not need a preview.
    let risky = args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir"
        )
    });
    if !risky {
        return Ok(None);
    }

    let mut roots: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() && !args[index].starts_with('-') {
        roots.push(args[index].clone());
        index += 1;
    }
    if roots.is_empty() {
        return Err("find requires an explicit starting path".to_owned());
    }
    for root in &roots {
        if root.starts_with('-') {
            return Err(format!(
                "find starting path {:?} looks like an option",
                root
            ));
        }
    }

    let mut spec = FindSpec {
        name_patterns: Vec::new(),
        types: Vec::new(),
        min_depth: 0,
        max_depth: None,
        delete: false,
    };
    let mut delete_index: Option<usize> = None;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-delete" => {
                if spec.delete {
                    return Err("find -delete appears more than once".to_owned());
                }
                spec.delete = true;
                delete_index = Some(index);
            }
            "-exec" | "-execdir" | "-ok" | "-okdir" => {
                return Err(format!(
                    "find {} is not previewed; use -delete with supported tests",
                    arg
                ));
            }
            "-L" | "-H" | "-follow" => {
                return Err(format!("find {} is not previewed", arg));
            }
            "-name" | "-iname" => {
                index += 1;
                let pattern = args
                    .get(index)
                    .ok_or_else(|| format!("find {arg} needs a pattern"))?;
                if pattern.is_empty() || pattern.contains('/') {
                    return Err(format!(
                        "find {arg} pattern {:?} is not supported by preview",
                        pattern
                    ));
                }
                validate_glob_pattern(pattern)?;
                spec.name_patterns.push((pattern.clone(), arg == "-iname"));
            }
            "-type" => {
                index += 1;
                let kind = args
                    .get(index)
                    .ok_or_else(|| "find -type needs a type".to_owned())?;
                let mut chars = kind.chars();
                let Some(kind_char) = chars.next() else {
                    return Err("find -type needs a type".to_owned());
                };
                if chars.next().is_some() || !matches!(kind_char, 'f' | 'd' | 'l') {
                    return Err(format!("find -type {:?} is not supported by preview", kind));
                }
                spec.types.push(kind_char);
            }
            "-maxdepth" | "-mindepth" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| format!("find {arg} needs a number"))?;
                let depth: usize = value
                    .parse()
                    .map_err(|_| format!("find {arg} value {:?} is not a number", value))?;
                if arg == "-maxdepth" {
                    spec.max_depth = Some(depth);
                } else {
                    spec.min_depth = depth;
                }
            }
            "-print" => {}
            other => {
                return Err(format!(
                    "find expression {:?} is not supported by preview",
                    other
                ));
            }
        }
        index += 1;
    }
    if let Some(index) = delete_index {
        if index + 1 != args.len() {
            return Err("find -delete must be the last expression".to_owned());
        }
    }
    if !spec.delete {
        return Ok(None);
    }

    let mut targets = Vec::new();
    let mut all_matches: Vec<String> = Vec::new();
    let mut warnings = Vec::new();
    let mut snapshot = Vec::new();
    let mut target_count = 0usize;
    let mut visited = 0usize;
    for raw_root in &roots {
        let root = resolve_path(cwd, raw_root)?;
        if trailing_syntax_dereferences_symlink(raw_root, &root) {
            return Err(format!(
                "find starting path {:?} dereferences a symlink; not previewed",
                raw_root
            ));
        }
        if std::fs::symlink_metadata(&root).is_err() {
            warnings.push(format!(
                "{} does not exist; find will report an error",
                quote_path(&root)
            ));
            snapshot.push(format!("root_missing {}", quote_path(&root)));
            continue;
        }
        walk_find(
            &root,
            0,
            &spec,
            &mut targets,
            &mut all_matches,
            &mut snapshot,
            &mut target_count,
            &mut visited,
            &mut warnings,
        );
    }
    let summary = format!(
        "find -delete would delete {} matching path{}",
        target_count,
        if target_count == 1 { "" } else { "s" }
    );
    let details = Vec::new();
    let fingerprint = preview_fingerprint(
        command,
        cwd,
        PreviewKind::FindDelete,
        &summary,
        &targets,
        target_count,
        &details,
        &warnings,
        &snapshot,
    );
    Ok(Some(CommandPreview {
        command: command.to_owned(),
        cwd: cwd.to_path_buf(),
        kind: PreviewKind::FindDelete,
        summary,
        targets,
        target_count,
        details,
        warnings,
        fingerprint,
        snapshot,
    }))
}

#[allow(clippy::too_many_arguments)]
fn walk_find(
    path: &Path,
    depth: usize,
    spec: &FindSpec,
    targets: &mut Vec<PreviewTarget>,
    all_matches: &mut Vec<String>,
    snapshot: &mut Vec<String>,
    target_count: &mut usize,
    visited: &mut usize,
    warnings: &mut Vec<String>,
) {
    if *visited >= MAX_SCOPE_ENTRIES {
        if !warnings
            .iter()
            .any(|warning| warning.contains("preview stopped after"))
        {
            warnings.push(format!(
                "preview stopped after {MAX_SCOPE_ENTRIES} entries; scope may be larger"
            ));
        }
        return;
    }
    *visited += 1;
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) => {
            warnings.push(format!("could not inspect {}: {err}", quote_path(path)));
            return;
        }
    };
    let file_type = metadata.file_type();
    let kind_char = if file_type.is_symlink() {
        'l'
    } else if file_type.is_dir() {
        'd'
    } else if file_type.is_file() {
        'f'
    } else {
        'o'
    };
    if depth >= spec.min_depth && matches_find(path, kind_char, spec) {
        *target_count += 1;
        let quoted = quote_path(path);
        all_matches.push(quoted.clone());
        if snapshot.len() < MAX_SCOPE_ENTRIES {
            snapshot.push(format!("match {}", metadata_snapshot(path, path)));
        }
        if targets.len() < MAX_PREVIEW_TARGETS {
            let target = probe_target(path, false);
            targets.push(target);
        } else if !warnings.iter().any(|warning| warning.contains("first")) {
            warnings.push(format!(
                "only the first {MAX_PREVIEW_TARGETS} targets are shown"
            ));
        }
    }
    if !file_type.is_dir() {
        return;
    }
    if let Some(max_depth) = spec.max_depth {
        if depth >= max_depth {
            return;
        }
    }
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(err) => {
            warnings.push(format!("could not list {}: {err}", quote_path(path)));
            return;
        }
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    children.sort();
    for child in children {
        if *visited >= MAX_SCOPE_ENTRIES {
            if !warnings
                .iter()
                .any(|warning| warning.contains("preview stopped after"))
            {
                warnings.push(format!(
                    "preview stopped after {MAX_SCOPE_ENTRIES} entries; scope may be larger"
                ));
            }
            return;
        }
        walk_find(
            &child,
            depth + 1,
            spec,
            targets,
            all_matches,
            snapshot,
            target_count,
            visited,
            warnings,
        );
    }
}

fn matches_find(path: &Path, kind: char, spec: &FindSpec) -> bool {
    if spec.types.iter().any(|expected| *expected != kind) {
        return false;
    }
    if spec.name_patterns.is_empty() {
        return true;
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    spec.name_patterns.iter().all(|(pattern, insensitive)| {
        if *insensitive {
            glob_match(&pattern.to_ascii_lowercase(), &name.to_ascii_lowercase())
        } else {
            glob_match(pattern, &name)
        }
    })
}

/// Rejects glob bracket syntax that [`glob_match`] does not implement, so a
/// preview cannot list fewer targets than the real `find -delete` deletes.
fn validate_glob_pattern(pattern: &str) -> Result<(), String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\\' => {
                // A trailing backslash is matched literally by glob_match.
                index = (index + 2).min(chars.len());
            }
            '[' => {
                let mut cursor = index + 1;
                if cursor < chars.len() && matches!(chars[cursor], '!' | '^') {
                    cursor += 1;
                }
                // A `]` immediately after `[` or the negation is a literal
                // member, not the end of the bracket expression.
                if cursor < chars.len() && chars[cursor] == ']' {
                    cursor += 1;
                }
                let Some(close) = (cursor..chars.len()).find(|&pos| {
                    if matches!(chars[pos], '\\' | '[') {
                        return false;
                    }
                    chars[pos] == ']'
                }) else {
                    return Err(format!(
                        "find glob pattern {:?} has an unsupported or unclosed bracket expression",
                        pattern
                    ));
                };
                if chars[cursor..close]
                    .iter()
                    .any(|ch| matches!(ch, '\\' | '['))
                {
                    return Err(format!(
                        "find glob pattern {:?} uses POSIX bracket classes or escapes that are not previewed",
                        pattern
                    ));
                }
                index = close + 1;
            }
            _ => index += 1,
        }
    }
    Ok(())
}

fn glob_match(pattern: &str, text: &str) -> bool {
    fn rec(pattern: &[char], text: &[char]) -> bool {
        match pattern.first() {
            None => text.is_empty(),
            Some('*') => {
                let mut rest = pattern;
                while rest.first() == Some(&'*') {
                    rest = &rest[1..];
                }
                if rest.is_empty() {
                    return true;
                }
                for index in 0..=text.len() {
                    if rec(rest, &text[index..]) {
                        return true;
                    }
                }
                false
            }
            Some('?') => !text.is_empty() && rec(&pattern[1..], &text[1..]),
            Some('\\') => {
                let Some(next) = pattern.get(1) else {
                    return text.first() == Some(&'\\') && rec(&[], &text[1..]);
                };
                text.first() == Some(next) && rec(&pattern[2..], &text[1..])
            }
            Some('[') => {
                let mut content_start = 1;
                if pattern
                    .get(content_start)
                    .is_some_and(|ch| matches!(ch, '!' | '^'))
                {
                    content_start += 1;
                }
                if pattern.get(content_start) == Some(&']') {
                    content_start += 1;
                }
                let Some(close) = (content_start..pattern.len()).find(|&pos| pattern[pos] == ']')
                else {
                    return text.first() == Some(&'[') && rec(&pattern[1..], &text[1..]);
                };
                let Some(&ch) = text.first() else {
                    return false;
                };
                let mut class = &pattern[1..close];
                let negated = matches!(class.first(), Some('!') | Some('^'));
                if negated {
                    class = &class[1..];
                }
                let mut matched = false;
                let mut index = 0;
                while index < class.len() {
                    if index + 2 < class.len() && class[index + 1] == '-' {
                        matched |= class[index] <= ch && ch <= class[index + 2];
                        index += 3;
                    } else {
                        matched |= class[index] == ch;
                        index += 1;
                    }
                }
                (matched != negated) && rec(&pattern[close + 1..], &text[1..])
            }
            Some(expected) => text.first() == Some(expected) && rec(&pattern[1..], &text[1..]),
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    rec(&pattern, &text)
}

fn git_output(cwd: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env("LC_ALL", "C")
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            stderr
        });
    }
    Ok(output.stdout)
}

fn git_text(cwd: &Path, args: &[&str]) -> Result<String, String> {
    git_output(cwd, args).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn git_succeeds(cwd: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env("LC_ALL", "C")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn ensure_git_worktree(cwd: &Path) -> Result<(), String> {
    if git_succeeds(cwd, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(())
    } else {
        Err("the preview directory is not inside a Git work tree".to_owned())
    }
}

fn truncate_lines(text: &str) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;
    for line in text.lines() {
        if lines.len() >= MAX_DETAIL_LINES || bytes + line.len() + 1 > MAX_DETAIL_BYTES {
            truncated = true;
            break;
        }
        bytes += line.len() + 1;
        lines.push(line.to_owned());
    }
    if truncated {
        lines.push("... (preview truncated)".to_owned());
    }
    (lines, truncated)
}

fn validate_git_path(raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err("empty Git paths are not previewed".to_owned());
    }
    if raw.starts_with(':') {
        return Err(format!("Git pathspec magic {:?} is not previewed", raw));
    }
    if raw.chars().any(|ch| matches!(ch, '*' | '?' | '[' | ']')) {
        return Err(format!("Git wildcard pathspec {:?} is not previewed", raw));
    }
    Ok(())
}

fn git_paths_snapshot(cwd: &Path, raws: &[String]) -> Vec<String> {
    raws.iter()
        .map(|raw| match resolve_path(cwd, raw) {
            Ok(path) => {
                let mut snapshot = Vec::new();
                collect_snapshot(&path, Path::new(raw), &mut snapshot, 64);
                snapshot.join("\n")
            }
            Err(reason) => format!("invalid {}: {reason}", shell_quote(raw)),
        })
        .collect()
}

fn analyze_git(
    command: &str,
    cwd: &Path,
    args: &[String],
) -> Result<Option<CommandPreview>, String> {
    let Some(subcommand) = args.first().map(String::as_str) else {
        return Ok(None);
    };
    if !matches!(subcommand, "checkout" | "switch" | "restore") {
        if subcommand.starts_with('-')
            && args
                .iter()
                .any(|arg| matches!(arg.as_str(), "checkout" | "switch" | "restore"))
        {
            return Err(
                "Git global options before checkout/switch/restore are not previewed".to_owned(),
            );
        }
        return Ok(None);
    }
    ensure_git_worktree(cwd)?;
    match subcommand {
        "checkout" => analyze_git_checkout(command, cwd, &args[1..]),
        "switch" => analyze_git_switch(command, cwd, &args[1..]),
        "restore" => analyze_git_restore(command, cwd, &args[1..]),
        _ => Ok(None),
    }
}

struct GitArgs {
    /// Allowed flags; value options are stored as `name=value`.
    flags: Vec<String>,
    before: Vec<String>,
    after: Vec<String>,
    saw_separator: bool,
}

/// Splits Git arguments into normalized flags (value options stored as
/// `name=value`) and positional words before and after `--`.
fn parse_git_args(
    args: &[String],
    allowed_flags: &[&str],
    takes_value: &[&str],
) -> Result<GitArgs, String> {
    let mut flags = Vec::new();
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut saw_separator = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if !saw_separator && arg == "--" {
            saw_separator = true;
            index += 1;
            continue;
        }
        if !saw_separator && arg.starts_with('-') && arg != "-" {
            let matched_flag = allowed_flags.iter().find(|flag| **flag == arg.as_str());
            let matched_value = takes_value.iter().find(|name| **name == arg.as_str());
            if let Some(flag) = matched_flag {
                flags.push((*flag).to_string());
            } else if let Some(name) = matched_value {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| format!("git option {name} needs a value"))?;
                flags.push(format!("{name}={value}"));
            } else if let Some((name, value)) = takes_value.iter().find_map(|name| {
                arg.strip_prefix(&format!("{name}="))
                    .map(|value| (*name, value))
            }) {
                flags.push(format!("{name}={value}"));
            } else {
                return Err(format!("git option {:?} is not supported by preview", arg));
            }
        } else if saw_separator {
            after.push(arg.clone());
        } else {
            before.push(arg.clone());
        }
        index += 1;
    }
    Ok(GitArgs {
        flags,
        before,
        after,
        saw_separator,
    })
}

fn flag_value<'a>(flags: &'a [String], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .find_map(|flag| flag.strip_prefix(&format!("{name}=")))
}

fn analyze_git_checkout(
    command: &str,
    cwd: &Path,
    args: &[String],
) -> Result<Option<CommandPreview>, String> {
    let GitArgs {
        flags,
        before,
        after,
        saw_separator,
    } = parse_git_args(
        args,
        &[
            "-q",
            "--quiet",
            "-f",
            "--force",
            "--progress",
            "--no-progress",
        ],
        &[],
    )?;
    if saw_separator {
        if after.is_empty() {
            return Err("git checkout -- needs at least one explicit path".to_owned());
        }
        if before.len() > 1 {
            return Err(
                "git checkout accepts at most one tree-ish before -- for preview".to_owned(),
            );
        }
        let source = before.first().cloned();
        let preview = git_checkout_paths(command, cwd, source, &after, &flags)?;
        return Ok(Some(preview));
    }
    if before.is_empty() {
        return Err("git checkout needs a branch, commit, or -- <path>".to_owned());
    }
    if before.len() > 1 {
        return Err(
            "git checkout with multiple path arguments is ambiguous without -- and is not previewed"
                .to_owned(),
        );
    }
    let target = &before[0];
    let target_is_ref = git_succeeds(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{target}^{{commit}}"),
        ],
    );
    let target_is_path = resolve_path(cwd, target)
        .ok()
        .is_some_and(|path| std::fs::symlink_metadata(&path).is_ok())
        || git_path_tracked(cwd, target);
    if target_is_ref && target_is_path {
        return Err(format!(
            "{:?} is both a ref and a path; use 'git checkout -- {}' to disambiguate",
            target,
            shell_quote(target)
        ));
    }
    if target_is_ref {
        return Ok(Some(git_checkout_branch(command, cwd, target, &flags)?));
    }
    if target_is_path {
        return Err(format!(
            "path checkout requires an explicit separator: 'git checkout -- {}'",
            shell_quote(target)
        ));
    }
    Err(format!("{:?} is not a known branch/commit or path", target))
}

fn git_path_tracked(cwd: &Path, raw: &str) -> bool {
    let Ok(output) = git_output(cwd, &["ls-files", "-z", "--", raw]) else {
        return false;
    };
    !output.is_empty()
}

fn git_checkout_paths(
    command: &str,
    cwd: &Path,
    source: Option<String>,
    raw_paths: &[String],
    flags: &[String],
) -> Result<CommandPreview, String> {
    for raw in raw_paths {
        validate_git_path(raw)?;
    }
    if let Some(source) = &source {
        if !git_succeeds(
            cwd,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{source}^{{commit}}"),
            ],
        ) {
            return Err(format!("unknown tree-ish {:?}", source));
        }
    }
    let mut args: Vec<String> = vec![
        "diff".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
        "--no-color".to_owned(),
    ];
    if let Some(source) = &source {
        args.push(source.clone());
    }
    args.push("--".to_owned());
    args.extend(raw_paths.iter().cloned());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let diff = git_text(cwd, &arg_refs).unwrap_or_default();
    let (details, _) = truncate_lines(&diff);
    let mut targets = Vec::new();
    let mut warnings = Vec::new();
    for raw in raw_paths {
        let path = resolve_path(cwd, raw)?;
        let mut target = probe_target(&path, false);
        target.note = Some(match &source {
            Some(source) => format!("restore from {}", shell_quote(source)),
            None => "restore from the index".to_owned(),
        });
        if source.is_none() && !git_path_tracked(cwd, raw) {
            warnings.push(format!(
                "{} is not tracked by the index; git checkout will report an error",
                target.quoted()
            ));
        }
        targets.push(target);
    }
    if flags.iter().any(|flag| flag == "-f" || flag == "--force") {
        warnings.push("--force can discard local changes".to_owned());
    }
    if details.is_empty() {
        warnings.push("no working-tree changes are shown for these paths".to_owned());
    }
    let summary = format!(
        "git checkout would restore {} path{} from {}",
        raw_paths.len(),
        if raw_paths.len() == 1 { "" } else { "s" },
        source
            .as_deref()
            .map(shell_quote)
            .unwrap_or_else(|| "the index".to_owned())
    );
    let target_count = targets.len();
    let snapshot = git_paths_snapshot(cwd, raw_paths);
    let fingerprint = preview_fingerprint(
        command,
        cwd,
        PreviewKind::GitCheckout,
        &summary,
        &targets,
        target_count,
        &details,
        &warnings,
        &snapshot,
    );
    Ok(CommandPreview {
        command: command.to_owned(),
        cwd: cwd.to_path_buf(),
        kind: PreviewKind::GitCheckout,
        summary,
        targets,
        target_count,
        details,
        warnings,
        fingerprint,
        snapshot,
    })
}

fn git_checkout_branch(
    command: &str,
    cwd: &Path,
    target: &str,
    flags: &[String],
) -> Result<CommandPreview, String> {
    git_switch_targets(cwd, target)?;
    let current_commit = git_text(cwd, &["rev-parse", "--verify", "HEAD"])
        .map(|text| text.trim().to_owned())
        .map_err(|_| "the repository has no commits to switch from".to_owned())?;
    let target_commit = git_text(
        cwd,
        &["rev-parse", "--verify", &format!("{target}^{{commit}}")],
    )?
    .trim()
    .to_owned();
    let current_branch = git_text(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map(|text| text.trim().to_owned())
        .ok();
    let target_branch = git_text(cwd, &["rev-parse", "--abbrev-ref", target])
        .map(|text| text.trim().to_owned())
        .ok()
        .filter(|name| name != "HEAD");
    let from =
        current_branch.unwrap_or_else(|| format!("detached {}", short_commit(&current_commit)));
    let to = target_branch
        .clone()
        .unwrap_or_else(|| format!("detached {}", short_commit(&target_commit)));

    let name_status = git_text(
        cwd,
        &[
            "diff",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--name-status",
            &current_commit,
            &target_commit,
        ],
    )
    .unwrap_or_default();
    let mut changed_paths: Vec<String> = Vec::new();
    let mut list_lines = Vec::new();
    for line in name_status.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let path = line
            .split_once('\t')
            .map(|(_, rest)| rest.rsplit_once('\t').map_or(rest, |(_, new)| new))
            .unwrap_or(line)
            .to_owned();
        if !path.is_empty() {
            changed_paths.push(path);
        }
        list_lines.push(line.to_owned());
    }
    let mut details = Vec::new();
    if !list_lines.is_empty() {
        details.push("Changed paths:".to_owned());
        for line in list_lines.iter().take(MAX_DETAIL_LINES) {
            details.push(line.clone());
        }
        if list_lines.len() > MAX_DETAIL_LINES {
            details.push("... (preview truncated)".to_owned());
        }
    }
    let stat = git_text(
        cwd,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--stat",
            &current_commit,
            &target_commit,
        ],
    )
    .unwrap_or_default();
    let (stat_lines, _) = truncate_lines(&stat);
    if !stat_lines.is_empty() {
        details.push("Diff stat:".to_owned());
        details.extend(stat_lines);
    }

    let mut warnings = Vec::new();
    let dirty = git_dirty_paths(cwd);
    let changed_set: BTreeSet<String> = changed_paths.iter().cloned().collect();
    let target_paths = git_tree_paths(cwd, &target_commit);
    let mut conflicts = Vec::new();
    for (path, status) in &dirty {
        if changed_set.contains(path) {
            conflicts.push(format!(
                "local {} on {} would be overwritten",
                status,
                shell_quote(path)
            ));
        } else if status == "untracked"
            && untracked_overlaps_target(path, &changed_set, &target_paths)
        {
            conflicts.push(format!(
                "untracked file {} would be overwritten",
                shell_quote(path)
            ));
        }
    }
    if !conflicts.is_empty() {
        warnings.push("local changes overlap the checkout:".to_owned());
        warnings.extend(conflicts);
    }
    if !dirty.is_empty()
        && flags
            .iter()
            .any(|flag| matches!(flag.as_str(), "-f" | "--force" | "--discard-changes"))
    {
        warnings.push(
            "--force/--discard-changes will discard local changes in the working tree".to_owned(),
        );
    }
    if target_branch.is_none() {
        warnings.push("checkout will leave HEAD detached".to_owned());
    }
    let repo_root = git_text(cwd, &["rev-parse", "--show-toplevel"])
        .map(|root| PathBuf::from(root.trim()))
        .unwrap_or_else(|_| cwd.to_path_buf());
    let mut targets = Vec::new();
    for path in changed_paths.iter().take(MAX_PREVIEW_TARGETS) {
        if let Ok(resolved) = resolve_path(&repo_root, path) {
            let mut target = probe_target(&resolved, false);
            target.note = Some("changed between the two commits".to_owned());
            targets.push(target);
        }
    }
    let target_count = changed_paths.len();
    if target_count > MAX_PREVIEW_TARGETS {
        warnings.push(format!(
            "only the first {MAX_PREVIEW_TARGETS} changed paths are shown"
        ));
    }
    let summary = format!(
        "{} would switch from {} to {} ({} changed path{})",
        if command.trim_start().starts_with("git switch") {
            "git switch"
        } else {
            "git checkout"
        },
        from,
        to,
        target_count,
        if target_count == 1 { "" } else { "s" }
    );
    let mut snapshot = vec![
        format!("head {current_commit}"),
        format!("target {target_commit}"),
        format!("dirty {dirty:?}"),
    ];
    snapshot.extend(changed_paths.iter().map(|path| format!("changed {path}")));
    let fingerprint = preview_fingerprint(
        command,
        cwd,
        PreviewKind::GitCheckout,
        &summary,
        &targets,
        target_count,
        &details,
        &warnings,
        &snapshot,
    );
    Ok(CommandPreview {
        command: command.to_owned(),
        cwd: cwd.to_path_buf(),
        kind: PreviewKind::GitCheckout,
        summary,
        targets,
        target_count,
        details,
        warnings,
        fingerprint,
        snapshot,
    })
}

fn short_commit(commit: &str) -> String {
    commit.chars().take(12).collect()
}

fn git_switch_targets(cwd: &Path, target: &str) -> Result<(), String> {
    if target.starts_with('-') {
        return Err(format!("invalid checkout target {:?}", target));
    }
    if !git_succeeds(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{target}^{{commit}}"),
        ],
    ) {
        return Err(format!("unknown branch or commit {:?}", target));
    }
    Ok(())
}

fn git_tree_paths(cwd: &Path, commit: &str) -> Vec<String> {
    git_output(cwd, &["ls-tree", "-r", "--name-only", "-z", commit])
        .map(|bytes| {
            bytes
                .split(|byte| *byte == 0)
                .filter(|entry| !entry.is_empty())
                .map(|entry| String::from_utf8_lossy(entry).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether two repository-relative paths are equal or one contains the other
/// at a path-component boundary (`foo` vs `foo/bar`).
fn paths_overlap(left: &str, right: &str) -> bool {
    let prefix = |ancestor: &str, path: &str| {
        path.len() > ancestor.len()
            && path.starts_with(ancestor)
            && path.as_bytes().get(ancestor.len()) == Some(&b'/')
    };
    left == right || prefix(left, right) || prefix(right, left)
}

/// An untracked path conflicts when the target tree adds the same path, a
/// path below it, or one of its ancestor directories replaces an untracked
/// file. Any overlapping path changed between the two commits is included too.
fn untracked_overlaps_target(
    path: &str,
    changed_set: &BTreeSet<String>,
    target_paths: &[String],
) -> bool {
    changed_set
        .iter()
        .any(|changed| paths_overlap(path, changed))
        || target_paths
            .iter()
            .any(|target| paths_overlap(path, target))
}

/// Returns `(path, status)` for tracked changes and `"untracked"` for
/// untracked files, using NUL-separated porcelain output.
fn git_dirty_paths(cwd: &Path) -> Vec<(String, String)> {
    let Ok(bytes) = git_output(
        cwd,
        &[
            "status",
            "--no-renames",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ],
    ) else {
        return Vec::new();
    };
    let tokens: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        index += 1;
        if token.len() < 4 {
            continue;
        }
        let code = String::from_utf8_lossy(&token[..2]).into_owned();
        let path = String::from_utf8_lossy(&token[3..]).into_owned();
        let status = if code == "??" {
            "untracked".to_owned()
        } else {
            format!("change ({})", code.trim())
        };
        out.push((path, status));
        if code.contains('R') || code.contains('C') {
            // Rename/copy entries include the original path as the next token.
            index += 1;
        }
    }
    out
}

fn analyze_git_switch(
    command: &str,
    cwd: &Path,
    args: &[String],
) -> Result<Option<CommandPreview>, String> {
    let GitArgs {
        flags,
        before,
        saw_separator,
        ..
    } = parse_git_args(
        args,
        &["-q", "--quiet", "-f", "--force", "--discard-changes"],
        &[],
    )?;
    if saw_separator {
        return Err("git switch does not take paths; use git restore -- <path>".to_owned());
    }
    if before.len() != 1 {
        return Err("git switch requires one branch or commit target for preview".to_owned());
    }
    let target = &before[0];
    if !git_succeeds(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{target}^{{commit}}"),
        ],
    ) {
        return Err(format!("unknown branch or commit {:?}", target));
    }
    Ok(Some(git_checkout_branch(command, cwd, target, &flags)?))
}

fn analyze_git_restore(
    command: &str,
    cwd: &Path,
    args: &[String],
) -> Result<Option<CommandPreview>, String> {
    let GitArgs {
        flags,
        before,
        after,
        saw_separator,
    } = parse_git_args(
        args,
        &[
            "-q",
            "--quiet",
            "-S",
            "--staged",
            "-W",
            "--worktree",
            "--progress",
            "--no-progress",
        ],
        &["-s", "--source"],
    )?;
    if saw_separator && !before.is_empty() {
        return Err(
            "git restore accepts paths only after --; extra arguments before -- are not previewed"
                .to_owned(),
        );
    }
    let raw_paths = if saw_separator { after } else { before };
    if raw_paths.is_empty() {
        return Err("git restore requires at least one explicit path".to_owned());
    }
    for raw in &raw_paths {
        validate_git_path(raw)?;
    }
    let source = flag_value(&flags, "--source")
        .or_else(|| flag_value(&flags, "-s"))
        .map(str::to_owned);
    if let Some(source) = &source {
        if !git_succeeds(
            cwd,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{source}^{{commit}}"),
            ],
        ) {
            return Err(format!("unknown restore source {:?}", source));
        }
    }
    let staged_flag = flags.iter().any(|flag| flag == "-S" || flag == "--staged");
    let worktree_flag = flags
        .iter()
        .any(|flag| flag == "-W" || flag == "--worktree");
    let default_worktree = !staged_flag && !worktree_flag;
    let staged = staged_flag;
    let worktree = worktree_flag || default_worktree;

    let mut details = Vec::new();
    if worktree {
        let mut diff_args: Vec<String> = vec![
            "diff".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "--no-color".to_owned(),
        ];
        if let Some(source) = &source {
            diff_args.push(source.clone());
        }
        diff_args.push("--".to_owned());
        diff_args.extend(raw_paths.iter().cloned());
        let arg_refs: Vec<&str> = diff_args.iter().map(String::as_str).collect();
        let diff = git_text(cwd, &arg_refs).unwrap_or_default();
        let (lines, _) = truncate_lines(&diff);
        if !lines.is_empty() {
            details.push("Working-tree diff:".to_owned());
            details.extend(lines);
        }
    }
    if staged {
        let mut diff_args: Vec<String> = vec![
            "diff".to_owned(),
            "--cached".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "--no-color".to_owned(),
        ];
        if let Some(source) = &source {
            diff_args.push(source.clone());
        }
        diff_args.push("--".to_owned());
        diff_args.extend(raw_paths.iter().cloned());
        let arg_refs: Vec<&str> = diff_args.iter().map(String::as_str).collect();
        let diff = git_text(cwd, &arg_refs).unwrap_or_default();
        let (lines, _) = truncate_lines(&diff);
        if !lines.is_empty() {
            details.push("Staged diff:".to_owned());
            details.extend(lines);
        }
    }
    let mut targets = Vec::new();
    let mut warnings = Vec::new();
    for raw in &raw_paths {
        let path = resolve_path(cwd, raw)?;
        let mut target = probe_target(&path, false);
        target.note = Some(if let Some(source) = &source {
            format!("restore from {}", shell_quote(source))
        } else if staged && !worktree {
            "restore the index".to_owned()
        } else {
            "restore from the index".to_owned()
        });
        targets.push(target);
    }
    if details.is_empty() {
        warnings.push("no changes are shown for these paths".to_owned());
    }
    let modes = match (staged, worktree) {
        (true, true) => "index and working tree",
        (true, false) => "index",
        (false, true) => "working tree",
        (false, false) => "nothing",
    };
    let summary = format!(
        "git restore would restore {} path{} in the {}",
        raw_paths.len(),
        if raw_paths.len() == 1 { "" } else { "s" },
        modes
    );
    let target_count = targets.len();
    let snapshot = git_paths_snapshot(cwd, &raw_paths);
    let fingerprint = preview_fingerprint(
        command,
        cwd,
        PreviewKind::GitRestore,
        &summary,
        &targets,
        target_count,
        &details,
        &warnings,
        &snapshot,
    );
    Ok(Some(CommandPreview {
        command: command.to_owned(),
        cwd: cwd.to_path_buf(),
        kind: PreviewKind::GitRestore,
        summary,
        targets,
        target_count,
        details,
        warnings,
        fingerprint,
        snapshot,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TMP: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "repterm-command-preview-{label}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ready(command: &str, cwd: &Path) -> CommandPreview {
        match analyze(command, cwd) {
            PreviewAnalysis::Ready(preview) => preview,
            other => panic!("expected ready preview for {command:?}, got {other:?}"),
        }
    }

    #[test]
    fn rm_previews_exact_targets_and_scope() {
        let dir = temp_dir("rm");
        std::fs::write(dir.join("a.txt"), "abc").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("b.txt"), "12345").unwrap();
        let preview = ready("rm -r a.txt sub missing", &dir);
        assert_eq!(preview.kind, PreviewKind::Remove);
        assert_eq!(preview.target_count, 3);
        assert_eq!(preview.targets[0].path, dir.join("a.txt"));
        assert_eq!(preview.targets[0].kind, TargetKind::File);
        assert_eq!(preview.targets[1].kind, TargetKind::Directory);
        let scope = preview.targets[1].scope.unwrap();
        assert_eq!(scope.entries, 1);
        assert_eq!(scope.files, 1);
        assert_eq!(scope.bytes, 5);
        assert_eq!(preview.targets[2].kind, TargetKind::Missing);
        assert!(!preview.targets[2].exists);
        let rendered = preview.render();
        assert!(rendered.contains("Advisory preview only"));
        assert!(rendered.contains("a.txt"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rm_counts_symlinks_without_following_them() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dir = temp_dir("rm-symlink");
            let outside = temp_dir("rm-outside");
            std::fs::write(outside.join("secret.txt"), "secret").unwrap();
            std::fs::create_dir_all(dir.join("tree")).unwrap();
            symlink(&outside, dir.join("tree").join("link")).unwrap();
            let preview = ready("rm -r tree", &dir);
            let scope = preview.targets[0].scope.unwrap();
            assert_eq!(scope.entries, 1);
            assert_eq!(scope.files, 0);
            assert_eq!(scope.dirs, 0);
            std::fs::remove_dir_all(&dir).ok();
            std::fs::remove_dir_all(&outside).ok();
        }
    }

    #[test]
    fn rm_path_quoting_handles_spaces_and_quotes() {
        let dir = temp_dir("rm-quote");
        std::fs::write(dir.join("my file.txt"), "x").unwrap();
        std::fs::write(dir.join("it's.txt"), "x").unwrap();
        std::fs::write(dir.join("a $b.txt"), "x").unwrap();
        let preview = ready("rm 'my file.txt' \"it's.txt\" 'a $b.txt'", &dir);
        assert_eq!(preview.target_count, 3);
        let rendered = preview.render();
        assert!(
            rendered.contains(&format!("'{}'", dir.join("my file.txt").display())),
            "{rendered}"
        );
        assert!(rendered.contains("it'\\''s.txt'"), "{rendered}");
        assert!(rendered.contains("a $b.txt'"), "{rendered}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unsupported_shell_syntax_is_refused() {
        let dir = temp_dir("unsupported");
        for command in [
            "rm a && rm b",
            "rm a | cat",
            "rm>/tmp/out file",
            "find<in . -delete",
            "git>log checkout main",
            "rm *",
            "rm $FILE",
            "rm $(pwd)/a",
            "rm `pwd`/a",
            "rm \"$FILE\"",
            "rm a\\ b",
            "rm 'unterminated",
            "rm ../a",
            "rm --unknown a",
            "echo hi; rm -rf build",
            "cd dir && rm -rf .",
            "rm;rm -rf x",
            "\\rm -rf x",
            "git checkout a b",
            "git -C . checkout main",
            "find . -name '*.tmp' -exec rm {} +",
            "find . -name '*.tmp' -delete -print",
            "find . -delete -name '*.tmp'",
            "if true; then rm -rf build; fi",
            "! rm -rf build",
            "echo \"$(cd /; rm -rf build)\"",
            "time rm -rf build",
        ] {
            assert!(
                matches!(analyze(command, &dir), PreviewAnalysis::Unsupported { .. }),
                "{command}"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn non_risky_commands_are_not_applicable() {
        assert_eq!(
            analyze("ls -la", Path::new(".")),
            PreviewAnalysis::NotApplicable
        );
        assert_eq!(
            analyze("git status", Path::new(".")),
            PreviewAnalysis::NotApplicable
        );
        assert_eq!(
            analyze("find . -name '*.rs'", Path::new(".")),
            PreviewAnalysis::NotApplicable
        );
        assert_eq!(
            analyze("echo rm -rf /", Path::new(".")),
            PreviewAnalysis::NotApplicable
        );
        assert_eq!(
            analyze("git log | head", Path::new(".")),
            PreviewAnalysis::NotApplicable
        );
        assert_eq!(
            analyze("find . -name '*.rs' | head", Path::new(".")),
            PreviewAnalysis::NotApplicable
        );
        assert_eq!(
            analyze("git add *.rs", Path::new(".")),
            PreviewAnalysis::NotApplicable
        );
        assert!(matches!(
            analyze("git log | git checkout main", Path::new(".")),
            PreviewAnalysis::Unsupported { .. }
        ));
    }

    #[test]
    fn find_rejects_unsupported_bracket_syntax() {
        let dir = temp_dir("find-glob");
        std::fs::write(dir.join("a1.tmp"), "x").unwrap();
        for command in [
            "find . -name '*[[:digit:]]*' -delete",
            "find . -name '[[:alpha:]]*' -delete",
        ] {
            assert!(
                matches!(analyze(command, &dir), PreviewAnalysis::Unsupported { .. }),
                "{command}"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn find_delete_previews_matching_paths() {
        let dir = temp_dir("find");
        std::fs::create_dir_all(dir.join("one/deep")).unwrap();
        std::fs::write(dir.join("one/a.tmp"), "x").unwrap();
        std::fs::write(dir.join("one/keep.txt"), "x").unwrap();
        std::fs::write(dir.join("one/deep/b.tmp"), "x").unwrap();
        let preview = ready("find . -name '*.tmp' -type f -delete", &dir);
        assert_eq!(preview.kind, PreviewKind::FindDelete);
        assert_eq!(preview.target_count, 2);
        let names: Vec<String> = preview
            .targets
            .iter()
            .map(|target| {
                target
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(names.contains(&"a.tmp".to_owned()));
        assert!(names.contains(&"b.tmp".to_owned()));

        let limited = ready("find . -maxdepth 2 -name '*.tmp' -delete", &dir);
        assert_eq!(limited.target_count, 1);
        assert_eq!(limited.targets[0].path, dir.join("one/a.tmp"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn find_refuses_trailing_slash_on_symlink_root() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dir = temp_dir("find-symlink-root");
            let outside = temp_dir("find-symlink-target");
            std::fs::write(outside.join("a.tmp"), "x").unwrap();
            symlink(&outside, dir.join("link")).unwrap();
            assert!(matches!(
                analyze("find link/ -delete", &dir),
                PreviewAnalysis::Unsupported { .. }
            ));
            assert!(matches!(
                analyze("find link/. -delete", &dir),
                PreviewAnalysis::Unsupported { .. }
            ));
            assert!(matches!(
                analyze("find link/./. -delete", &dir),
                PreviewAnalysis::Unsupported { .. }
            ));
            std::fs::remove_dir_all(&dir).ok();
            std::fs::remove_dir_all(&outside).ok();
        }
    }

    #[test]
    fn rm_refuses_trailing_syntax_on_symlink() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dir = temp_dir("rm-symlink-trailing");
            let outside = temp_dir("rm-symlink-trailing-target");
            std::fs::write(outside.join("secret.txt"), "secret").unwrap();
            symlink(&outside, dir.join("link")).unwrap();
            for command in ["rm -rf link/", "rm -rf link/.", "rm -rf link/./."] {
                assert!(
                    matches!(analyze(command, &dir), PreviewAnalysis::Unsupported { .. }),
                    "{command}"
                );
            }
            // A plain symlink (no trailing syntax) is still previewed and
            // counted without following it.
            let preview = ready("rm -r link", &dir);
            assert_eq!(preview.targets[0].kind, TargetKind::Symlink);
            std::fs::remove_dir_all(&dir).ok();
            std::fs::remove_dir_all(&outside).ok();
        }
    }

    #[test]
    fn find_stops_after_visited_entry_cap() {
        let dir = temp_dir("find-cap");
        std::fs::create_dir_all(dir.join("one/two")).unwrap();
        std::fs::write(dir.join("one/match.tmp"), "x").unwrap();
        let spec = FindSpec {
            name_patterns: vec![("*.tmp".to_owned(), false)],
            types: Vec::new(),
            min_depth: 0,
            max_depth: None,
            delete: true,
        };
        let mut targets = Vec::new();
        let mut all_matches = Vec::new();
        let mut snapshot = Vec::new();
        let mut target_count = 0;
        let mut visited = MAX_SCOPE_ENTRIES - 1;
        let mut warnings = Vec::new();
        walk_find(
            &dir,
            0,
            &spec,
            &mut targets,
            &mut all_matches,
            &mut snapshot,
            &mut target_count,
            &mut visited,
            &mut warnings,
        );
        assert_eq!(visited, MAX_SCOPE_ENTRIES);
        assert!(
            warnings.iter().any(|warning| warning.contains("entries")),
            "{warnings:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rm_revalidation_detects_filesystem_races() {
        let dir = temp_dir("race-rm");
        std::fs::write(dir.join("target.txt"), "one").unwrap();
        let preview = ready("rm target.txt", &dir);
        revalidate(&preview).unwrap();
        std::fs::write(dir.join("target.txt"), "changed").unwrap();
        assert!(revalidate(&preview).is_err());
        std::fs::remove_file(dir.join("target.txt")).unwrap();
        assert!(revalidate(&preview).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn directory_scope_change_invalidates_rm_preview() {
        let dir = temp_dir("race-dir");
        std::fs::create_dir_all(dir.join("build")).unwrap();
        std::fs::write(dir.join("build/one"), "1").unwrap();
        let preview = ready("rm -r build", &dir);
        std::fs::write(dir.join("build/two"), "2").unwrap();
        assert!(revalidate(&preview).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn find_revalidation_detects_new_matches() {
        let dir = temp_dir("race-find");
        std::fs::write(dir.join("one.tmp"), "1").unwrap();
        let preview = ready("find . -name '*.tmp' -delete", &dir);
        revalidate(&preview).unwrap();
        std::fs::write(dir.join("two.tmp"), "2").unwrap();
        assert!(revalidate(&preview).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn root_rm_preview_does_not_walk_the_whole_filesystem() {
        let preview = ready("rm -rf /", Path::new("."));
        assert_eq!(preview.target_count, 1);
        assert!(preview
            .warnings
            .iter()
            .any(|w| w.contains("filesystem root")));
        assert!(preview.render().contains("Advisory preview only"));
    }

    fn init_git(dir: &Path) {
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(dir)
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", dir)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.test")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.test")
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?}");
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("file.txt"), "line one\nline two\n").unwrap();
        run(&["add", "file.txt"]);
        run(&["commit", "-q", "-m", "initial"]);
    }

    #[test]
    fn git_checkout_paths_show_diff_and_detect_races() {
        let dir = temp_dir("git-path");
        init_git(&dir);
        std::fs::write(dir.join("file.txt"), "line one\nchanged\n").unwrap();
        let preview = ready("git checkout -- file.txt", &dir);
        assert_eq!(preview.kind, PreviewKind::GitCheckout);
        assert_eq!(preview.target_count, 1);
        assert!(
            preview.details.iter().any(|line| line == "+changed"),
            "{:?}",
            preview.details
        );
        revalidate(&preview).unwrap();
        std::fs::write(dir.join("file.txt"), "line one\nchanged again\n").unwrap();
        assert!(revalidate(&preview).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn git_checkout_branch_lists_changes_and_conflicts() {
        let dir = temp_dir("git-branch");
        init_git(&dir);
        let status = Command::new("git")
            .current_dir(&dir)
            .args(["checkout", "-q", "-b", "feature"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &dir)
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::write(dir.join("file.txt"), "feature line\n").unwrap();
        assert!(Command::new("git")
            .current_dir(&dir)
            .args(["commit", "-q", "-am", "feature"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.test")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.test")
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .current_dir(&dir)
            .args(["checkout", "-q", "main"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &dir)
            .status()
            .unwrap()
            .success());
        std::fs::write(dir.join("file.txt"), "dirty local change\n").unwrap();
        let preview = ready("git checkout feature", &dir);
        assert_eq!(preview.kind, PreviewKind::GitCheckout);
        assert!(preview.summary.contains("main"));
        assert!(preview.summary.contains("feature"));
        assert!(preview.target_count >= 1);
        let rendered = preview.render();
        assert!(rendered.contains("local changes overlap"), "{rendered}");
        assert!(rendered.contains("file.txt"), "{rendered}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn git_restore_previews_worktree_and_staged() {
        let dir = temp_dir("git-restore");
        init_git(&dir);
        std::fs::write(dir.join("file.txt"), "changed\n").unwrap();
        let preview = ready("git restore file.txt", &dir);
        assert_eq!(preview.kind, PreviewKind::GitRestore);
        assert!(preview.summary.contains("working tree"));
        assert!(!preview.summary.contains("index"));
        assert!(preview.details.iter().any(|line| line.contains("changed")));
        let staged = ready("git restore --staged file.txt", &dir);
        assert!(staged.summary.contains("the index"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn git_checkout_warns_on_untracked_prefix_conflicts() {
        let run = |dir: &Path, args: &[&str]| {
            let status = Command::new("git")
                .current_dir(dir)
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", dir)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.test")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.test")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };

        // Untracked file `foo` vs target adding `foo/bar`.
        let dir = temp_dir("git-untracked-child");
        init_git(&dir);
        run(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::create_dir_all(dir.join("foo")).unwrap();
        std::fs::write(dir.join("foo/bar"), "tracked\n").unwrap();
        run(&dir, &["add", "foo/bar"]);
        run(&dir, &["commit", "-q", "-m", "add foo/bar"]);
        run(&dir, &["checkout", "-q", "main"]);
        std::fs::write(dir.join("foo"), "untracked\n").unwrap();
        let preview = ready("git checkout -f feature", &dir);
        assert!(
            preview
                .warnings
                .iter()
                .any(|warning| warning.contains("untracked file") && warning.contains("foo")),
            "{:?}",
            preview.warnings
        );
        std::fs::remove_dir_all(&dir).ok();

        // Untracked directory file `foo/x` vs target adding file `foo`.
        let dir = temp_dir("git-untracked-parent");
        init_git(&dir);
        run(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("foo"), "tracked\n").unwrap();
        run(&dir, &["add", "foo"]);
        run(&dir, &["commit", "-q", "-m", "add foo"]);
        run(&dir, &["checkout", "-q", "main"]);
        std::fs::create_dir_all(dir.join("foo")).unwrap();
        std::fs::write(dir.join("foo/x"), "untracked\n").unwrap();
        let preview = ready("git checkout -f feature", &dir);
        assert!(
            preview
                .warnings
                .iter()
                .any(|warning| warning.contains("untracked file") && warning.contains("foo/x")),
            "{:?}",
            preview.warnings
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn glob_matching_supports_wildcards_and_classes() {
        assert!(glob_match("*.tmp", "a.tmp"));
        assert!(!glob_match("*.tmp", "a.txt"));
        assert!(glob_match("file?.txt", "file1.txt"));
        assert!(glob_match("[ab]*.log", "b.log"));
        assert!(!glob_match("[!ab]*.log", "a.log"));
        assert!(glob_match("[]a]*.tmp", "]x.tmp"));
        assert!(glob_match("[]a]*.tmp", "ax.tmp"));
        assert!(!glob_match("[!]]*", "].tmp"));
        assert!(glob_match("[!]]*", "a.tmp"));
    }
}
