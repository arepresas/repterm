//! Project environment detection and explicit loading.
//!
//! Detection only checks whether supported configuration files exist. It never
//! reads or executes them. Loading always runs through an explicit user action
//! and displays the exact command that will run, because tools such as direnv
//! and Nix evaluate project-controlled configuration.
//!
//! Sensitive values are redacted from summaries, errors and debug output. The
//! raw values only live in memory long enough to start a new tab; they are
//! never written to session files, logs or chat context.
//!
//! Assumption: per-action loading is the opt-in. There is intentionally no
//! setting that can auto-load a project environment on tab creation or restore.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_DISPLAY_VALUE_CHARS: usize = 120;
const MAX_ERROR_CHARS: usize = 800;
pub const SUPPORTED_FILES: &str =
    ".envrc, mise.toml, .mise.toml, mise.local.toml, .config/mise/config.toml, .config/mise/config.local.toml, flake.nix and shell.nix";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectEnvironmentKind {
    Direnv,
    Mise,
    Asdf,
    Nix,
}

impl ProjectEnvironmentKind {
    pub const ALL: [Self; 4] = [Self::Direnv, Self::Mise, Self::Asdf, Self::Nix];

    pub fn label(self) -> &'static str {
        match self {
            Self::Direnv => "direnv",
            Self::Mise => "mise",
            Self::Asdf => "asdf",
            Self::Nix => "nix",
        }
    }

    /// Parses command output for this tool. Direnv and mise emit JSON diffs;
    /// asdf and Nix expose a complete environment.
    pub fn parse_output(self, output: &str) -> Result<ParsedEnvironment, EnvError> {
        parse_environment_output(self, output)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum EnvironmentState {
    Detected,
    Loading,
    Loaded,
    Failed,
    Cancelled,
}

impl EnvironmentState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Detected => "not loaded",
            Self::Loading => "loading",
            Self::Loaded => "loaded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl EnvCommand {
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .map(shell_quote)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectEnvironment {
    pub kind: ProjectEnvironmentKind,
    pub root: PathBuf,
    /// The configuration file that was detected. Detection inspects metadata
    /// only and never opens this file.
    pub file: PathBuf,
    pub command: EnvCommand,
    pub explanation: String,
    /// True when the command prints the complete environment rather than a
    /// diff. Used to keep the change summary focused on differences.
    pub full_environment: bool,
}

impl ProjectEnvironment {
    pub fn source_name(&self) -> String {
        self.file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("environment")
            .to_owned()
    }

    pub fn label(&self) -> String {
        format!("{} ({})", self.kind.label(), self.source_name())
    }

    #[allow(dead_code)]
    pub fn command_line(&self) -> String {
        self.command.display()
    }

    #[allow(dead_code)]
    pub fn load(&self) -> Result<LoadedEnvironment, EnvError> {
        self.load_with(&AtomicBool::new(false), DEFAULT_TIMEOUT)
    }

    #[allow(dead_code)]
    pub fn load_cancelable(&self, cancel: Arc<AtomicBool>) -> Result<LoadedEnvironment, EnvError> {
        self.load_with(&cancel, DEFAULT_TIMEOUT)
    }

    /// Runs the tool with a bounded timeout and cooperative cancellation.
    /// Callers must invoke this only after the user explicitly chooses to load
    /// the environment.
    pub fn load_with(
        &self,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<LoadedEnvironment, EnvError> {
        if cancel.load(Ordering::SeqCst) {
            return Err(EnvError::Cancelled);
        }
        let baseline = self.full_environment.then(current_environment);
        let process =
            run_cancelable(&self.command, &self.root, cancel, timeout).map_err(|failure| {
                match failure {
                    RunFailure::Spawn(message) => self.spawn_error(message),
                    RunFailure::Cancelled => EnvError::Cancelled,
                    RunFailure::Timeout => EnvError::Timeout {
                        timeout,
                        command: redact_sensitive_text(&self.command.display()),
                    },
                }
            })?;
        if !process.success {
            return Err(self.command_error(&process));
        }
        let parsed = self.kind.parse_output(&process.stdout)?;
        let mut unset = parsed.unset;
        if let Some(baseline) = baseline.as_ref() {
            unset.extend(
                baseline
                    .keys()
                    .filter(|key| !parsed.vars.contains_key(*key))
                    .cloned(),
            );
        }
        let changes = build_changes(&parsed.vars, &unset, baseline.as_ref());
        Ok(LoadedEnvironment {
            kind: self.kind,
            source: self.file.clone(),
            root: self.root.clone(),
            vars: parsed.vars,
            unset,
            changes,
        })
    }

    fn spawn_error(&self, message: String) -> EnvError {
        let tool = self.command.program.clone();
        let hint = match self.kind {
            ProjectEnvironmentKind::Direnv => {
                "Install direnv and make sure `direnv` is on PATH. Review and run `direnv allow` yourself if needed; repterm never sources .envrc directly."
            }
            ProjectEnvironmentKind::Mise => {
                "Install mise and make sure `mise` is on PATH, then retry loading the project environment."
            }
            ProjectEnvironmentKind::Asdf => {
                "Install asdf and make sure `asdf` is on PATH, then retry loading .tool-versions."
            }
            ProjectEnvironmentKind::Nix => {
                "Install Nix and make sure `nix` and `nix-shell` are on PATH, then retry loading the project environment."
            }
        };
        EnvError::Unavailable {
            tool,
            detail: format!("{message}. {hint}"),
        }
    }

    fn command_error(&self, process: &ProcessOutput) -> EnvError {
        let detail = if process.stderr.trim().is_empty() {
            process.stdout.trim()
        } else {
            process.stderr.trim()
        };
        let redacted = redact_sensitive_text(detail);
        let status = process
            .code
            .map(|code| format!(" (exit {code})"))
            .unwrap_or_default();
        let hint = match self.kind {
            ProjectEnvironmentKind::Direnv => {
                "Check that .envrc is valid and allowed; run `direnv allow` yourself after reviewing it."
            }
            ProjectEnvironmentKind::Mise => {
                "Check the mise configuration and tool installation, then retry."
            }
            ProjectEnvironmentKind::Asdf => {
                "Check the plugins and tool versions listed in .tool-versions, then retry."
            }
            ProjectEnvironmentKind::Nix => {
                "Check flake.nix or shell.nix and that the required tools are installed, then retry."
            }
        };
        let evidence = if redacted.is_empty() {
            String::new()
        } else {
            format!(": {redacted}")
        };
        EnvError::Failed {
            command: redact_sensitive_text(&self.command.display()),
            detail: clip_chars(&format!("{status}{evidence}. {hint}"), MAX_ERROR_CHARS),
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ParsedEnvironment {
    pub vars: BTreeMap<String, String>,
    pub unset: BTreeSet<String>,
}

impl std::fmt::Debug for ParsedEnvironment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedEnvironment")
            .field("vars", &self.vars.keys().collect::<Vec<_>>())
            .field("unset", &self.unset)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvChange {
    pub name: String,
    /// Redacted display value. `None` means the variable is unset.
    pub value: Option<String>,
    pub redacted: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct LoadedEnvironment {
    pub kind: ProjectEnvironmentKind,
    pub source: PathBuf,
    pub root: PathBuf,
    /// Raw values used only to spawn a new tab. Never persisted or logged.
    pub vars: BTreeMap<String, String>,
    pub unset: BTreeSet<String>,
    pub changes: Vec<EnvChange>,
}

impl LoadedEnvironment {
    pub fn active_environment(&self) -> ActiveEnvironment {
        ActiveEnvironment {
            kind: self.kind,
            source: self.source.clone(),
            state: EnvironmentState::Loaded,
            var_count: self.vars.len(),
            change_count: self.changes.len(),
        }
    }
}

impl std::fmt::Debug for LoadedEnvironment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedEnvironment")
            .field("kind", &self.kind)
            .field("source", &self.source)
            .field("root", &self.root)
            .field("vars", &self.vars.keys().collect::<Vec<_>>())
            .field("unset", &self.unset)
            .field("changes", &self.changes)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveEnvironment {
    pub kind: ProjectEnvironmentKind,
    pub source: PathBuf,
    pub state: EnvironmentState,
    pub var_count: usize,
    pub change_count: usize,
}

impl ActiveEnvironment {
    pub fn source_name(&self) -> String {
        self.source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("environment")
            .to_owned()
    }

    pub fn label(&self) -> String {
        format!("{} ({})", self.kind.label(), self.source_name())
    }

    pub fn badge(&self) -> String {
        format!("env {} {}", self.label(), self.state.label())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvError {
    Cancelled,
    Timeout {
        timeout: Duration,
        command: String,
    },
    Unavailable {
        tool: String,
        detail: String,
    },
    Failed {
        command: String,
        detail: String,
    },
    InvalidOutput {
        kind: ProjectEnvironmentKind,
        detail: String,
    },
}

impl std::fmt::Display for EnvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "Environment load was cancelled."),
            Self::Timeout { timeout, command } => write!(
                f,
                "`{command}` timed out after {} second(s). Check the tool configuration or retry; nothing was applied.",
                timeout.as_secs().max(1)
            ),
            Self::Unavailable { tool, detail } => write!(f, "`{tool}` could not run: {detail}"),
            Self::Failed { command, detail } => write!(f, "`{command}` failed: {detail}"),
            Self::InvalidOutput { kind, detail } => write!(
                f,
                "Could not parse {} environment output: {detail}. Check that the installed {} supports the command shown.",
                kind.label(),
                kind.label()
            ),
        }
    }
}

impl std::error::Error for EnvError {}

/// Detects supported project environment files at or above `dir`.
///
/// The nearest directory containing a supported file wins, matching the way
/// direnv and mise resolve project configuration. Only file metadata is read;
/// no project file is opened or executed.
pub fn detect(dir: &Path) -> Vec<ProjectEnvironment> {
    let start = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(dir))
            .unwrap_or_else(|_| dir.to_path_buf())
    };
    let mut current = Some(start.as_path());
    while let Some(root) = current {
        let found = detect_in_directory(root);
        if !found.is_empty() {
            return found;
        }
        current = root.parent();
    }
    Vec::new()
}

/// Alias used by callers that prefer the explicit project-environment verb.
#[allow(dead_code)]
pub fn detect_project_environments(dir: &Path) -> Vec<ProjectEnvironment> {
    detect(dir)
}

fn detect_in_directory(root: &Path) -> Vec<ProjectEnvironment> {
    let mut sources = Vec::new();
    let envrc = root.join(".envrc");
    if is_file(&envrc) {
        sources.push(source(
            ProjectEnvironmentKind::Direnv,
            root,
            envrc,
            EnvCommand::new("direnv", ["export", "json"]),
            "Runs `direnv export json` in the project directory. direnv evaluates the project-controlled .envrc script and returns environment changes.",
            false,
        ));
    }

    for relative in [
        "mise.toml",
        ".mise.toml",
        "mise.local.toml",
        ".config/mise/config.toml",
        ".config/mise/config.local.toml",
    ] {
        let path = root.join(relative);
        if is_file(&path) {
            let name = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            sources.push(source(
                ProjectEnvironmentKind::Mise,
                root,
                path,
                EnvCommand::new("mise", ["env", "--json"]),
                &format!(
                    "Runs `mise env --json` in the project directory. mise reads {name} and its configuration chain to return environment changes."
                ),
                false,
            ));
            break;
        }
    }

    let flake = root.join("flake.nix");
    if is_file(&flake) {
        sources.push(source(
            ProjectEnvironmentKind::Nix,
            root,
            flake,
            EnvCommand::new("nix", ["develop", "--command", "env", "-0"]),
            "Runs `nix develop --command env -0` in the project directory. Nix evaluates flake.nix and enters its development shell to read the environment.",
            true,
        ));
    }

    let shell_nix = root.join("shell.nix");
    if is_file(&shell_nix) {
        sources.push(source(
            ProjectEnvironmentKind::Nix,
            root,
            shell_nix,
            EnvCommand::new("nix-shell", ["--run", "env -0"]),
            "Runs `nix-shell --run 'env -0'` in the project directory. nix-shell evaluates shell.nix and reads the resulting shell environment.",
            true,
        ));
    }

    sources
}

fn source(
    kind: ProjectEnvironmentKind,
    root: &Path,
    file: PathBuf,
    command: EnvCommand,
    explanation: &str,
    full_environment: bool,
) -> ProjectEnvironment {
    let root_name = root.display();
    ProjectEnvironment {
        kind,
        root: root.to_path_buf(),
        file,
        command,
        explanation: explanation.replace("the project directory", &root_name.to_string()),
        full_environment,
    }
}

fn is_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

pub fn parse_environment_output(
    kind: ProjectEnvironmentKind,
    output: &str,
) -> Result<ParsedEnvironment, EnvError> {
    match kind {
        ProjectEnvironmentKind::Direnv | ProjectEnvironmentKind::Mise => {
            parse_json_output(kind, output)
        }
        ProjectEnvironmentKind::Asdf | ProjectEnvironmentKind::Nix => parse_env_dump(kind, output),
    }
}

fn parse_json_output(
    kind: ProjectEnvironmentKind,
    output: &str,
) -> Result<ParsedEnvironment, EnvError> {
    let value: Value =
        serde_json::from_str(output.trim()).map_err(|err| EnvError::InvalidOutput {
            kind,
            detail: format!("expected a JSON object: {err}"),
        })?;
    let object = value.as_object().ok_or_else(|| EnvError::InvalidOutput {
        kind,
        detail: "expected a JSON object of environment variables".to_owned(),
    })?;
    let mut parsed = ParsedEnvironment::default();
    for (key, value) in object {
        if key.trim().is_empty() {
            continue;
        }
        match value {
            Value::Null => {
                parsed.unset.insert(key.clone());
            }
            Value::String(text) => {
                parsed.vars.insert(key.clone(), text.clone());
            }
            Value::Bool(_) | Value::Number(_) => {
                parsed.vars.insert(key.clone(), value.to_string());
            }
            Value::Array(_) | Value::Object(_) => {
                return Err(EnvError::InvalidOutput {
                    kind,
                    detail: format!("value for {key} must be a string or null"),
                });
            }
        }
    }
    Ok(parsed)
}

fn parse_env_dump(
    kind: ProjectEnvironmentKind,
    output: &str,
) -> Result<ParsedEnvironment, EnvError> {
    let mut parsed = ParsedEnvironment::default();
    let mut saw_entry = false;
    if output.contains('\0') {
        for entry in output.split('\0') {
            if entry.is_empty() {
                continue;
            }
            if let Some((key, value)) = entry.split_once('=') {
                if !key.is_empty() {
                    parsed.vars.insert(key.to_owned(), value.to_owned());
                    saw_entry = true;
                }
            }
        }
    } else {
        for line in output.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                if !key.is_empty() {
                    parsed.vars.insert(key.to_owned(), value.to_owned());
                    saw_entry = true;
                }
            }
        }
    }
    if !saw_entry && !output.trim().is_empty() {
        return Err(EnvError::InvalidOutput {
            kind,
            detail: "expected KEY=VALUE entries".to_owned(),
        });
    }
    Ok(parsed)
}

fn current_environment() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(key, value)| {
            Some((
                key.into_string().ok()?,
                value.to_string_lossy().into_owned(),
            ))
        })
        .collect()
}

fn build_changes(
    vars: &BTreeMap<String, String>,
    unset: &BTreeSet<String>,
    baseline: Option<&BTreeMap<String, String>>,
) -> Vec<EnvChange> {
    let mut changes = Vec::new();
    match baseline {
        Some(baseline) => {
            for (name, value) in vars {
                if baseline.get(name) != Some(value) {
                    changes.push(redacted_change(name, Some(value)));
                }
            }
            for name in unset {
                if !vars.contains_key(name) {
                    changes.push(EnvChange {
                        name: name.clone(),
                        value: None,
                        redacted: false,
                    });
                }
            }
        }
        None => {
            for (name, value) in vars {
                changes.push(redacted_change(name, Some(value)));
            }
            for name in unset {
                if !vars.contains_key(name) {
                    changes.push(EnvChange {
                        name: name.clone(),
                        value: None,
                        redacted: false,
                    });
                }
            }
        }
    }
    changes.sort_by(|left, right| left.name.cmp(&right.name));
    changes
}

fn redacted_change(name: &str, value: Option<&str>) -> EnvChange {
    match value {
        None => EnvChange {
            name: name.to_owned(),
            value: None,
            redacted: false,
        },
        Some(raw) => {
            let redacted = name.eq_ignore_ascii_case("DIRENV_DIFF")
                || sensitive_env_key(name)
                || contains_secret_pattern(raw);
            let shown = if redacted {
                "<redacted>".to_owned()
            } else {
                clip_chars(raw, MAX_DISPLAY_VALUE_CHARS)
            };
            EnvChange {
                name: name.to_owned(),
                value: Some(shown),
                redacted,
            }
        }
    }
}

/// True when the variable name conventionally holds a credential or token.
/// Variable names are matched by underscore-separated words so harmless names
/// such as `MONKEY` are not treated as a key.
pub fn sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    if contains_secret_pattern(key) {
        return true;
    }
    if upper == "DIRENV_DIFF"
        || upper.contains("PASSWORD")
        || upper.ends_with("_PWD")
        || upper.contains("DATABASE_URL")
        || upper.contains("CONNECTION_STRING")
        || upper.contains("PRIVATE_KEY")
        || upper.contains("ACCESS_KEY")
        || upper.contains("CREDENTIAL")
    {
        return true;
    }
    upper
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .any(|word| {
            matches!(
                word,
                "TOKEN"
                    | "SECRET"
                    | "PASSWORD"
                    | "PASS"
                    | "PASSWD"
                    | "PASSPHRASE"
                    | "KEY"
                    | "APIKEY"
                    | "AUTH"
                    | "AUTHORIZATION"
                    | "CREDS"
                    | "COOKIE"
                    | "CREDENTIAL"
                    | "CREDENTIALS"
                    | "PRIVATE"
                    | "CERT"
                    | "SESSION"
            )
        })
}

/// Redacts a value for display when either its key or its value looks
/// sensitive. Non-sensitive values are clipped so a long environment dump
/// cannot crowd the panel.
#[allow(dead_code)]
pub fn redact_env_value(key: &str, value: &str) -> String {
    if sensitive_env_key(key) || contains_secret_pattern(value) {
        "<redacted>".to_owned()
    } else {
        clip_chars(value, MAX_DISPLAY_VALUE_CHARS)
    }
}

/// Redacts credential-looking lines and assignments from tool output before it
/// appears in an error message or log.
pub fn redact_sensitive_text(text: &str) -> String {
    let mut output = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        if contains_secret_pattern(trimmed) {
            output.push("<redacted>".to_owned());
        } else {
            output.push(redact_assignments(trimmed));
        }
    }
    clip_chars(&output.join("\n"), MAX_ERROR_CHARS)
}

fn redact_assignments(line: &str) -> String {
    let mut parts = Vec::new();
    for word in line.split_whitespace() {
        if let Some((name, _)) = word.split_once('=') {
            if sensitive_env_key(name.trim_matches(['"', '\''])) {
                parts.push(format!("{name}=<redacted>"));
                continue;
            }
        }
        parts.push(word.to_owned());
    }
    parts.join(" ")
}

/// Mirrors the persistence credential filter so unsafe values are redacted
/// here even when this module is compiled without the persistence module.
fn contains_secret_pattern(text: &str) -> bool {
    let upper = text.to_ascii_uppercase();
    let lower = text.to_ascii_lowercase();
    upper.contains("_TOKEN")
        || upper.contains("TOKEN=")
        || upper.contains("_SECRET")
        || upper.contains("SECRET=")
        || upper.contains("_KEY")
        || upper.contains("KEY=")
        || upper.contains("_PASSWORD")
        || upper.contains("PASSWORD=")
        || upper.contains("PASSWORD")
        || upper.contains("_PWD")
        || upper.contains("_PASS")
        || upper.contains("PASS=")
        || upper.contains("_PASSWD")
        || upper.contains("PASSWD=")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "sk")
        || lower.contains("akia")
        || lower.contains("xox")
        || lower.contains("glpat-")
        || lower.contains("npm_")
        || lower.contains("bearer ")
        || lower.contains("database_url")
        || lower.contains("ghp_")
        || lower.contains("github_pat_")
        || has_userinfo_secret(&lower)
        || has_password_flag(&lower)
        || has_sensitive_assignment(text)
}

/// Detects credential assignments in common text formats, including
/// `PASSWORD = value`, `token: value` and `{"password":"value"}`.
fn has_sensitive_assignment(text: &str) -> bool {
    for (index, ch) in text.char_indices() {
        if ch != '=' && ch != ':' {
            continue;
        }
        let prefix = text[..index].trim_end();
        let prefix = prefix.strip_suffix(['"', '\'']).unwrap_or(prefix);
        let key = prefix
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        if !key.is_empty() && sensitive_env_key(key) {
            return true;
        }
    }
    false
}

fn has_userinfo_secret(lower: &str) -> bool {
    lower.match_indices('@').any(|(at, _)| {
        let start = lower[..at]
            .rfind([' ', '\t', '"', '\''])
            .map(|i| i + 1)
            .unwrap_or(0);
        lower[start..at].contains(':')
    })
}

fn has_password_flag(lower: &str) -> bool {
    let tool = lower.split_whitespace().next();
    let mut parts = lower.split_whitespace().peekable();
    while let Some(part) = parts.next() {
        if part == "-u" || part == "--user" {
            return parts.peek().is_some_and(|value| value.contains(':'));
        }
        if part
            .strip_prefix("--user=")
            .is_some_and(|value| value.contains(':'))
        {
            return true;
        }
        if part
            .strip_prefix("-u")
            .is_some_and(|value| !value.is_empty() && value.contains(':'))
        {
            return true;
        }
        if let Some(value) = part
            .strip_prefix("--password=")
            .or_else(|| part.strip_prefix("--passwd="))
        {
            return !value.is_empty();
        }
        if part == "--password" || part == "--passwd" {
            return parts.peek().is_some_and(|value| !value.is_empty());
        }
        if let Some(value) = part.strip_prefix("-p") {
            if !value.is_empty() {
                return true;
            }
            return matches!(tool, Some("mysql" | "mysqldump" | "psql" | "sshpass"));
        }
    }
    false
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    let safe = value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "-_./:@,+=".contains(ch));
    if safe {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let keep = max.saturating_sub(1);
    let mut clipped: String = text.chars().take(keep).collect();
    clipped.push('…');
    clipped
}

struct ProcessOutput {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

enum RunFailure {
    Spawn(String),
    Cancelled,
    Timeout,
}

fn run_cancelable(
    command: &EnvCommand,
    cwd: &Path,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<ProcessOutput, RunFailure> {
    if cancel.load(Ordering::SeqCst) {
        return Err(RunFailure::Cancelled);
    }
    let mut builder = Command::new(&command.program);
    builder
        .args(&command.args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        builder.process_group(0);
    }
    let mut child = builder
        .spawn()
        .map_err(|err| RunFailure::Spawn(format!("could not start process: {err}")))?;
    let pid = child.id();
    let stdout_reader = child.stdout.take();
    let stderr_reader = child.stderr.take();
    let (reader_tx, reader_rx) = std::sync::mpsc::channel::<(bool, Vec<u8>)>();
    let mut pending_readers = 0;
    if let Some(reader) = stdout_reader {
        let tx = reader_tx.clone();
        pending_readers += 1;
        std::thread::spawn(move || {
            let _ = tx.send((false, read_bounded(reader, MAX_OUTPUT_BYTES)));
        });
    }
    if let Some(reader) = stderr_reader {
        let tx = reader_tx.clone();
        pending_readers += 1;
        std::thread::spawn(move || {
            let _ = tx.send((true, read_bounded(reader, MAX_OUTPUT_BYTES)));
        });
    }
    drop(reader_tx);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(err) => {
                kill_process(&mut child);
                let _ = child.wait();
                return Err(RunFailure::Spawn(format!(
                    "could not wait for process: {err}"
                )));
            }
        }
        if started.elapsed() >= timeout {
            kill_process(&mut child);
            let _ = child.wait();
            return Err(RunFailure::Timeout);
        }
        if cancel.load(Ordering::SeqCst) {
            kill_process(&mut child);
            let _ = child.wait();
            return Err(RunFailure::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    while pending_readers > 0 {
        if cancel.load(Ordering::SeqCst) {
            kill_process_group(pid);
            return Err(RunFailure::Cancelled);
        }
        if started.elapsed() >= timeout {
            kill_process_group(pid);
            return Err(RunFailure::Timeout);
        }
        match reader_rx.recv_timeout(Duration::from_millis(20)) {
            Ok((true, bytes)) => {
                stderr = bytes;
                pending_readers -= 1;
            }
            Ok((false, bytes)) => {
                stdout = bytes;
                pending_readers -= 1;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(ProcessOutput {
        success: status.success(),
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn read_bounded(mut reader: impl Read, limit: usize) -> Vec<u8> {
    let mut output = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let remaining = limit.saturating_sub(output.len());
                if remaining > 0 {
                    output.extend_from_slice(&buffer[..count.min(remaining)]);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    output
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    // The child leads its own process group, so killing the group also stops
    // any helper shell or tool process that is keeping the output pipes open.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

fn kill_process(child: &mut Child) {
    kill_process_group(child.id());
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::mpsc;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("repterm-project-env-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn custom_source(
        kind: ProjectEnvironmentKind,
        program: &str,
        args: &[&str],
    ) -> ProjectEnvironment {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        ProjectEnvironment {
            kind,
            root: temp_dir(&format!("custom-{sequence}")),
            file: PathBuf::from("/tmp/project/.envrc"),
            command: EnvCommand::new(program, args.iter().copied()),
            explanation: "test".to_owned(),
            full_environment: matches!(
                kind,
                ProjectEnvironmentKind::Asdf | ProjectEnvironmentKind::Nix
            ),
        }
    }

    #[test]
    fn detection_finds_supported_files_without_executing_them() {
        let dir = temp_dir("detect");
        let marker = dir.join("executed");
        let envrc = dir.join(".envrc");
        std::fs::write(&envrc, format!("touch '{}'\n", marker.display())).unwrap();
        std::fs::write(dir.join("mise.toml"), "[tools]\n").unwrap();
        std::fs::write(dir.join(".tool-versions"), "nodejs 22\n").unwrap();
        std::fs::write(dir.join("flake.nix"), "{}\n").unwrap();
        std::fs::write(dir.join("shell.nix"), "{}\n").unwrap();

        let found = detect(&dir);
        let kinds: Vec<ProjectEnvironmentKind> = found.iter().map(|item| item.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ProjectEnvironmentKind::Direnv,
                ProjectEnvironmentKind::Mise,
                ProjectEnvironmentKind::Nix,
                ProjectEnvironmentKind::Nix,
            ]
        );
        assert_eq!(found.len(), 4);
        assert_eq!(found[0].file, envrc);
        assert_eq!(found[0].command.program, "direnv");
        assert_eq!(found[0].command.args, vec!["export", "json"]);
        assert_eq!(found[1].command.program, "mise");
        assert_eq!(found[1].command.args, vec!["env", "--json"]);
        assert_eq!(found[2].command.program, "nix");
        assert_eq!(
            found[2].command.args,
            vec!["develop", "--command", "env", "-0"]
        );
        assert_eq!(found[3].command.program, "nix-shell");
        assert_eq!(found[3].command.args, vec!["--run", "env -0"]);
        assert!(!marker.exists(), "detection must not execute project files");
        for source in &found {
            assert!(source.explanation.contains(&dir.display().to_string()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detection_walks_to_the_nearest_parent_and_ignores_unrelated_files() {
        let dir = temp_dir("walk");
        let child = dir.join("nested").join("src");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(dir.join(".envrc"), "export FOO=bar\n").unwrap();
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();

        let found = detect(&child);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, ProjectEnvironmentKind::Direnv);
        assert_eq!(found[0].root, dir);

        let empty = temp_dir("empty");
        assert!(detect(&empty).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn command_display_quotes_project_paths_and_arguments() {
        let command = EnvCommand::new("nix-shell", ["--run", "env -0"]);
        assert_eq!(command.display(), "nix-shell --run 'env -0'");
        let source = custom_source(
            ProjectEnvironmentKind::Direnv,
            "direnv",
            &["export", "json"],
        );
        assert_eq!(source.command_line(), "direnv export json");
    }

    #[test]
    fn parses_json_diffs_and_unsets() {
        let parsed = ProjectEnvironmentKind::Direnv
            .parse_output(r#"{"FOO":"bar","COUNT":3,"OLD":null}"#)
            .unwrap();
        assert_eq!(parsed.vars.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(parsed.vars.get("COUNT").map(String::as_str), Some("3"));
        assert!(parsed.unset.contains("OLD"));
        assert!(matches!(
            ProjectEnvironmentKind::Mise.parse_output("[]"),
            Err(EnvError::InvalidOutput { .. })
        ));
        assert!(matches!(
            ProjectEnvironmentKind::Direnv.parse_output("not json"),
            Err(EnvError::InvalidOutput { .. })
        ));
    }

    #[test]
    fn parses_nul_and_line_environment_dumps() {
        let parsed = ProjectEnvironmentKind::Nix
            .parse_output("FOO=bar\0PATH=/bin:/usr/bin\0")
            .unwrap();
        assert_eq!(parsed.vars.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(
            parsed.vars.get("PATH").map(String::as_str),
            Some("/bin:/usr/bin")
        );

        let lines = ProjectEnvironmentKind::Asdf
            .parse_output("FOO=bar\nEMPTY=\n")
            .unwrap();
        assert_eq!(lines.vars.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(lines.vars.get("EMPTY").map(String::as_str), Some(""));
        assert!(matches!(
            ProjectEnvironmentKind::Asdf.parse_output("not an env dump"),
            Err(EnvError::InvalidOutput { .. })
        ));
    }

    #[test]
    fn changes_redact_sensitive_keys_and_values() {
        let parsed = ProjectEnvironmentKind::Direnv
            .parse_output(
                r#"{"API_TOKEN":"hunter2","PUBLIC":"visible","DATABASE_URL":"postgres://user:pass@host/db","REMOVED":null}"#,
            )
            .unwrap();
        let changes = build_changes(&parsed.vars, &parsed.unset, None);
        let token = changes
            .iter()
            .find(|change| change.name == "API_TOKEN")
            .unwrap();
        assert!(token.redacted);
        assert_eq!(token.value.as_deref(), Some("<redacted>"));
        let url = changes
            .iter()
            .find(|change| change.name == "DATABASE_URL")
            .unwrap();
        assert!(url.redacted);
        assert!(!format!("{changes:?}").contains("hunter2"));
        assert!(!format!("{changes:?}").contains("pass@"));
        let public = changes
            .iter()
            .find(|change| change.name == "PUBLIC")
            .unwrap();
        assert!(!public.redacted);
        assert_eq!(public.value.as_deref(), Some("visible"));
        let removed = changes
            .iter()
            .find(|change| change.name == "REMOVED")
            .unwrap();
        assert_eq!(removed.value, None);
        assert!(sensitive_env_key("GITHUB_TOKEN"));
        assert!(sensitive_env_key("my_api_key"));
        assert!(sensitive_env_key("DB_PASS"));
        assert!(sensitive_env_key("REDIS_PASS"));
        assert!(sensitive_env_key("SMTP_PASS"));
        assert!(!sensitive_env_key("MONKEY"));
        assert!(!sensitive_env_key("VIRTUAL_ENV"));
        for key in ["DB_PASS", "REDIS_PASS", "SMTP_PASS"] {
            let change = redacted_change(key, Some("hunter2"));
            assert!(change.redacted, "{key}");
            assert_eq!(change.value.as_deref(), Some("<redacted>"));
        }
        assert!(contains_secret_pattern("PASS=hunter2"));
        assert!(!redact_sensitive_text("PASSWORD = hunter2").contains("hunter2"));
        assert!(!redact_sensitive_text("token: hunter2").contains("hunter2"));
        assert!(!redact_sensitive_text(r#"{"password":"hunter2"}"#).contains("hunter2"));
        for key in [
            "GPG_PASSPHRASE",
            "SERVICE_CREDS",
            "AUTHORIZATION",
            "DIRENV_DIFF",
        ] {
            assert!(sensitive_env_key(key), "{key}");
        }
        let blob = redacted_change("DIRENV_DIFF", Some("compressed-secret-blob"));
        assert!(blob.redacted);
        assert_eq!(blob.value.as_deref(), Some("<redacted>"));
        assert!(
            !redact_sensitive_text("Authorization: Basic dXNlcjpwYXNz").contains("dXNlcjpwYXNz")
        );
        assert!(!redact_sensitive_text("PASSPHRASE=hunter2").contains("hunter2"));
        assert!(!redact_sensitive_text("SERVICE_CREDS=hunter2").contains("hunter2"));
        assert!(sensitive_env_key("PGPASSWORD"));
        assert!(sensitive_env_key("DBPASSWORD"));
        assert!(sensitive_env_key("MYSQL_PWD"));
        for key in ["PGPASSWORD", "DBPASSWORD", "MYSQL_PWD"] {
            let change = redacted_change(key, Some("hunter2"));
            assert!(change.redacted, "{key}");
            assert_eq!(change.value.as_deref(), Some("<redacted>"));
        }
        assert!(!redact_sensitive_text("PGPASSWORD=hunter2").contains("hunter2"));
        assert!(!redact_sensitive_text("MYSQL_PWD").contains("MYSQL_PWD"));
        assert!(!redact_sensitive_text("MYSQL_PWD=secret").contains("secret"));
        assert!(
            !redact_env_value("HTTP_HEADERS", "Authorization: Basic dXNlcjpwYXNz")
                .contains("dXNlcjpwYXNz")
        );
    }

    #[test]
    fn parsed_environment_debug_does_not_leak_values() {
        let parsed = ParsedEnvironment {
            vars: BTreeMap::from([
                ("API_TOKEN".to_owned(), "hunter2".to_owned()),
                ("PUBLIC".to_owned(), "visible".to_owned()),
            ]),
            unset: BTreeSet::from(["REMOVED".to_owned()]),
        };
        let debug = format!("{parsed:?}");
        assert!(debug.contains("API_TOKEN"));
        assert!(debug.contains("PUBLIC"));
        assert!(debug.contains("REMOVED"));
        assert!(!debug.contains("hunter2"));
        assert!(!debug.contains("visible"));
    }

    #[cfg(unix)]
    #[test]
    fn loaded_environment_debug_and_errors_do_not_leak_values() {
        let source = ProjectEnvironment {
            kind: ProjectEnvironmentKind::Direnv,
            root: temp_dir("debug"),
            file: PathBuf::from("/tmp/project/.envrc"),
            command: EnvCommand::new("sh", ["-c", "printf '{\"SECRET_TOKEN\":\"topsecret\"}'"]),
            explanation: "test".to_owned(),
            full_environment: false,
        };
        let loaded = source.load().unwrap();
        assert_eq!(
            loaded.vars.get("SECRET_TOKEN").map(String::as_str),
            Some("topsecret")
        );
        let debug = format!("{loaded:?}");
        assert!(debug.contains("<redacted>") || !debug.contains("topsecret"));
        assert!(!debug.contains("topsecret"));
        assert!(loaded.changes.iter().all(|change| !change
            .value
            .as_deref()
            .is_some_and(|value| value.contains("topsecret"))));

        let failure = ProjectEnvironment {
            kind: ProjectEnvironmentKind::Direnv,
            root: temp_dir("failure"),
            file: PathBuf::from("/tmp/project/.envrc"),
            command: EnvCommand::new("sh", ["-c", "echo 'AWS_SECRET=supersecret' >&2; exit 7"]),
            explanation: "test".to_owned(),
            full_environment: false,
        }
        .load()
        .unwrap_err();
        let message = failure.to_string();
        assert!(message.contains("direnv allow"), "{message}");
        assert!(!message.contains("supersecret"), "{message}");
        assert!(message.contains("<redacted>"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn missing_tool_and_invalid_output_produce_actionable_errors() {
        let source = ProjectEnvironment {
            kind: ProjectEnvironmentKind::Mise,
            root: temp_dir("missing"),
            file: PathBuf::from("/tmp/project/mise.toml"),
            command: EnvCommand::new("repterm-tool-that-does-not-exist-xyz", Vec::<String>::new()),
            explanation: "test".to_owned(),
            full_environment: false,
        };
        let error = source.load().unwrap_err();
        let message = error.to_string();
        assert!(message.contains("Install mise"), "{message}");

        let invalid = ProjectEnvironment {
            kind: ProjectEnvironmentKind::Mise,
            root: temp_dir("invalid"),
            file: PathBuf::from("/tmp/project/mise.toml"),
            command: EnvCommand::new("sh", ["-c", "printf 'not json'"]),
            explanation: "test".to_owned(),
            full_environment: false,
        }
        .load()
        .unwrap_err();
        assert!(
            invalid.to_string().contains("Could not parse mise"),
            "{invalid}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn full_environment_output_keeps_only_changed_variables() {
        let source = ProjectEnvironment {
            kind: ProjectEnvironmentKind::Nix,
            root: temp_dir("full"),
            file: PathBuf::from("/tmp/project/shell.nix"),
            command: EnvCommand::new(
                "sh",
                [
                    "-c",
                    "printf 'REPTERM_ENV_TEST=value\\0HOME=%s\\0' \"$HOME\"",
                ],
            ),
            explanation: "test".to_owned(),
            full_environment: true,
        };
        let loaded = source.load().unwrap();
        assert_eq!(
            loaded.vars.get("REPTERM_ENV_TEST").map(String::as_str),
            Some("value")
        );
        assert!(loaded
            .changes
            .iter()
            .any(|change| change.name == "REPTERM_ENV_TEST"));
        assert!(!loaded.changes.iter().any(|change| change.name == "HOME"));
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_stops_a_running_tool_promptly() {
        let source = custom_source(ProjectEnvironmentKind::Direnv, "sh", &["-c", "sleep 30"]);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let result = source.load_with(&worker_cancel, Duration::from_secs(10));
            let _ = tx.send(result);
        });
        std::thread::sleep(Duration::from_millis(80));
        cancel.store(true, Ordering::SeqCst);
        let started = Instant::now();
        let result = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        handle.join().unwrap();
        assert_eq!(result.unwrap_err(), EnvError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2));

        let cancelled = AtomicBool::new(true);
        let source = custom_source(ProjectEnvironmentKind::Direnv, "sh", &["-c", "true"]);
        assert_eq!(
            source
                .load_with(&cancelled, Duration::from_secs(1))
                .unwrap_err(),
            EnvError::Cancelled
        );
    }

    #[cfg(unix)]
    #[test]
    fn timeout_stops_a_hung_tool_and_reports_the_command() {
        let source = custom_source(ProjectEnvironmentKind::Direnv, "sh", &["-c", "sleep 30"]);
        let started = Instant::now();
        let error = source
            .load_with(&AtomicBool::new(false), Duration::from_millis(80))
            .unwrap_err();
        assert!(matches!(error, EnvError::Timeout { .. }));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(error.to_string().contains("timed out"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn timeout_and_cancel_do_not_block_on_descendant_holding_pipes() {
        let source = custom_source(
            ProjectEnvironmentKind::Direnv,
            "sh",
            &["-c", "sleep 30 & exit 0"],
        );
        let started = Instant::now();
        let error = source
            .load_with(&AtomicBool::new(false), Duration::from_millis(120))
            .unwrap_err();
        assert!(matches!(error, EnvError::Timeout { .. }));
        assert!(started.elapsed() < Duration::from_secs(2));

        let source = custom_source(
            ProjectEnvironmentKind::Direnv,
            "sh",
            &["-c", "sleep 30 & exit 0"],
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let result = source.load_with(&worker_cancel, Duration::from_secs(10));
            let _ = tx.send(result);
        });
        std::thread::sleep(Duration::from_millis(80));
        cancel.store(true, Ordering::SeqCst);
        let started = Instant::now();
        let result = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        handle.join().unwrap();
        assert_eq!(result.unwrap_err(), EnvError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn redaction_handles_credential_lines_and_assignments() {
        let text = "line one\nAWS_SECRET=abc123\nFOO=bar\nPASSWORD=hidden";
        let redacted = redact_sensitive_text(text);
        assert!(redacted.contains("line one"));
        assert!(redacted.contains("FOO=bar"));
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("hidden"));
        assert!(redacted.contains("<redacted>"));
    }
}
