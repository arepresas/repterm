//! First-class SSH sessions built on the system OpenSSH client.
//!
//! repterm never stores passwords or private key contents. It reads the host
//! metadata needed for the picker from `~/.ssh/config` and then runs `ssh`
//! with the selected `Host` alias, so OpenSSH keeps handling identities,
//! agents, `known_hosts` and authentication prompts.
//!
//! Remote command blocks use an opt-in marker channel that rides the encrypted
//! SSH PTY: the remote prompt hooks emit title sequences such as
//! `repterm:start:<command>`. The host consumes those title events and feeds
//! them into the same local marker buffer used by local shells. No extra port,
//! socket or network service is opened.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Title prefix reserved for the remote marker channel. A remote prompt must
/// opt in before these titles are interpreted.
pub const TITLE_MARKER_PREFIX: &str = "repterm:";

/// Upper bound for a title marker payload. Terminal titles are short; a larger
/// value is either a misbehaving prompt or a malicious remote process.
const MAX_MARKER_TITLE: usize = 8192;

/// An SSH `Host` entry reduced to the fields the picker and command builder
/// need. `IdentityFile` is shown for context but not persisted by repterm; the
/// system client reads it from the user's config.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshHost {
    /// `Host` alias passed to OpenSSH. Its config supplies user, port and keys.
    pub alias: String,
    pub host_name: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    /// OpenSSH `RemoteCommand`, offered as an optional startup command.
    pub remote_command: Option<String>,
}

impl SshHost {
    pub fn label(&self) -> String {
        let host = if self.host_name.trim().is_empty() {
            self.alias.clone()
        } else {
            self.host_name.clone()
        };
        let user = self.user.as_deref().unwrap_or("");
        let mut label = if user.is_empty() {
            host
        } else {
            format!("{user}@{host}")
        };
        if let Some(port) = self.port.filter(|port| *port != 22) {
            label.push_str(&format!(":{port}"));
        }
        label
    }

    pub fn session(&self, marker_channel: bool) -> RemoteSession {
        RemoteSession {
            alias: self.alias.clone(),
            host_name: self.host_name.clone(),
            user: self.user.clone(),
            port: self.port,
            marker_channel,
            connected: true,
        }
    }

    pub fn from_session(session: &RemoteSession) -> Self {
        Self {
            alias: session.alias.clone(),
            host_name: session.host_name.clone(),
            user: session.user.clone(),
            port: session.port,
            identity_file: None,
            remote_command: None,
        }
    }
}

/// The persisted identity of a remote pane. Startup commands are intentionally
/// absent: they can contain arbitrary command text and are never written to a
/// workspace file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteSession {
    pub alias: String,
    pub host_name: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    /// Whether the opt-in remote marker channel was requested.
    pub marker_channel: bool,
    /// Last known connection state. Restored sessions start connected.
    pub connected: bool,
}

impl RemoteSession {
    pub fn label(&self) -> String {
        SshHost::from_session(self).label()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteMarker {
    /// The remote shell accepted the probe and needs its shell-specific hooks.
    Shell(String),
    Started(String),
    Finished(Option<i32>),
    Cwd(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum SshError {
    Empty,
    OptionLike,
    Invalid,
}

impl std::fmt::Display for SshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "SSH host is empty"),
            Self::OptionLike => {
                write!(f, "SSH host cannot start with '-'")
            }
            Self::Invalid => {
                write!(f, "SSH host contains whitespace or control characters")
            }
        }
    }
}

impl std::error::Error for SshError {}

/// Parses `~/.ssh/config`-style text. Only concrete `Host` aliases declared at
/// the top level of the file are listed; wildcard and negated patterns are
/// skipped because they are not selectable targets. `Include` directives are
/// not followed and global options or `Host *` defaults are not merged, so the
/// picker shows the values declared in each host's own block. OpenSSH still
/// resolves the real connection when the alias is passed to the system client.
/// `Match` blocks end the current host so conditional options are not exposed
/// as unconditional ones.
pub fn parse_config(content: &str) -> Vec<SshHost> {
    let mut hosts: Vec<SshHost> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut in_host = false;
    for raw in content.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = split_option(line) else {
            continue;
        };
        if key.eq_ignore_ascii_case("Host") {
            current.clear();
            in_host = true;
            for alias in value.split_whitespace() {
                if !selectable_alias(alias) {
                    continue;
                }
                hosts.push(SshHost {
                    alias: alias.to_owned(),
                    host_name: alias.to_owned(),
                    ..SshHost::default()
                });
                current.push(hosts.len() - 1);
            }
            continue;
        }
        if key.eq_ignore_ascii_case("Match") {
            current.clear();
            in_host = false;
            continue;
        }
        if !in_host {
            continue;
        }
        for index in &current {
            let host = &mut hosts[*index];
            if key.eq_ignore_ascii_case("HostName") {
                if !value.trim().is_empty() {
                    host.host_name = expand_host_placeholders(value, &host.alias);
                }
            } else if key.eq_ignore_ascii_case("User") {
                host.user = non_empty(value);
            } else if key.eq_ignore_ascii_case("Port") {
                host.port = value.trim().parse::<u16>().ok();
            } else if key.eq_ignore_ascii_case("IdentityFile") {
                host.identity_file = non_empty(value).map(expand_home);
            } else if key.eq_ignore_ascii_case("RemoteCommand") {
                host.remote_command = non_empty(value).filter(|command| {
                    !command.eq_ignore_ascii_case("none") && !command.eq_ignore_ascii_case("false")
                });
            }
        }
    }
    // OpenSSH takes the first obtained value for an option. Merge repeated
    // aliases in order and only fill fields the earlier block left unset.
    let mut merged: Vec<SshHost> = Vec::new();
    for host in hosts {
        let Some(existing) = merged.iter_mut().find(|entry| entry.alias == host.alias) else {
            merged.push(host);
            continue;
        };
        if existing.host_name == existing.alias && host.host_name != host.alias {
            existing.host_name = host.host_name;
        }
        if existing.user.is_none() {
            existing.user = host.user;
        }
        if existing.port.is_none() {
            existing.port = host.port;
        }
        if existing.identity_file.is_none() {
            existing.identity_file = host.identity_file;
        }
        if existing.remote_command.is_none() {
            existing.remote_command = host.remote_command;
        }
    }
    merged
}

/// Loads the user's SSH config. A missing file is an empty list so the picker
/// can explain how to add a `Host` entry instead of failing the whole dialog.
pub fn load_config() -> std::io::Result<Vec<SshHost>> {
    load_config_from(&config_path())
}

pub fn load_config_from(path: &Path) -> std::io::Result<Vec<SshHost>> {
    match std::fs::read_to_string(path) {
        Ok(content) => Ok(parse_config(&content)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

pub fn config_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".ssh")
        .join("config")
}

/// Binary used for SSH panes. `REPTERM_SSH` is primarily useful for tests and
/// for users who keep a wrapper around the system client.
pub fn ssh_binary() -> String {
    std::env::var("REPTERM_SSH")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "ssh".to_owned())
}

/// Builds the argument vector for `ssh`. The target stays a separate argument,
/// so shell metacharacters in a user-typed startup command cannot become a
/// local command. A leading `-` is rejected to prevent option injection.
///
/// `RemoteCommand=none` always clears any value inherited from
/// `~/.ssh/config`. Without a startup command, OpenSSH would run that command
/// instead of an interactive shell; with one, OpenSSH would reject passing
/// both a config RemoteCommand and the positional command line.
pub fn ssh_args(alias: &str, startup_command: Option<&str>) -> Result<Vec<String>, SshError> {
    validate_alias(alias)?;
    let command = startup_command
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let mut args = vec![
        "-t".to_owned(),
        "-o".to_owned(),
        "RemoteCommand=none".to_owned(),
    ];
    args.push(alias.to_owned());
    if let Some(command) = command {
        if command.starts_with('-') {
            return Err(SshError::OptionLike);
        }
        args.push(command.to_owned());
    }
    Ok(args)
}

pub fn validate_alias(alias: &str) -> Result<(), SshError> {
    let alias = alias.trim();
    if alias.is_empty() {
        return Err(SshError::Empty);
    }
    if alias.starts_with('-') {
        return Err(SshError::OptionLike);
    }
    if alias
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(SshError::Invalid);
    }
    Ok(())
}

/// Printable command line for the picker preview. Arguments are quoted so the
/// preview never suggests that a startup command is split locally.
pub fn command_line(alias: &str, startup_command: Option<&str>) -> String {
    let command = startup_command
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let mut parts = vec![
        "ssh".to_owned(),
        "-t".to_owned(),
        "-o".to_owned(),
        "RemoteCommand=none".to_owned(),
    ];
    parts.push(shell_quote_arg(alias.trim()));
    if let Some(command) = command {
        parts.push(shell_quote_arg(command));
    }
    parts.join(" ")
}

pub fn shell_quote_arg(text: &str) -> String {
    if !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | ':' | '@'))
    {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Portable probe sent only while no authentication prompt is waiting. OpenSSH
/// flushes queued tty input (`TCSAFLUSH`) at password, passphrase and host-key
/// prompts, so the host waits for the prompt to clear and retries the probe.
pub fn remote_probe_command() -> &'static str {
    " printf '\\033]2;repterm:shell;%s\\007' \"$SHELL\"\n"
}

/// Detects an OpenSSH authentication prompt on the terminal's current line.
/// While one is visible OpenSSH is reading the answer from the tty, and a
/// queued marker probe would be discarded or consumed as that answer.
pub fn is_auth_prompt(line: &str) -> bool {
    // OpenSSH prompts follow the client locale, so match the password and
    // confirmation wording of the common locales as well as English. A false
    // positive only defers the marker probe; a miss would feed the probe to
    // the authentication prompt as its answer.
    let line = line.to_lowercase();
    [
        "password",
        "passphrase",
        "yes/no",
        "authenticity of host",
        "are you sure you want to continue connecting",
        "verification code",
        "one-time password",
        "enter pin",
        // French
        "mot de passe",
        "phrase de passe",
        "(oui/non",
        // German
        "passwort",
        "ja/nein",
        // Spanish and Portuguese
        "contraseña",
        "senha",
        // Dutch and Polish
        "wachtwoord",
        "hasło",
        // Russian, Chinese, Japanese and Korean
        "пароль",
        "(да/нет",
        "密码",
        "パスワード",
        "비밀번호",
    ]
    .iter()
    .any(|needle| line.contains(needle))
}

/// Shell-specific hooks that emit title markers. Unsupported shells return
/// `None`, so the caller keeps command blocks explicitly disabled.
pub fn remote_marker_setup_command(shell: &str) -> Option<String> {
    match shell_name(shell) {
        "bash" => Some(
            " __repterm_ssh_in_command=0; __repterm_ssh_in_prompt=0; __repterm_ssh_last_status=0; __repterm_ssh_prev_debug=$(trap -p DEBUG); __repterm_ssh_prev_debug=${__repterm_ssh_prev_debug#trap -- }; __repterm_ssh_prev_debug=${__repterm_ssh_prev_debug% DEBUG}; __repterm_ssh_prev_debug=${__repterm_ssh_prev_debug#\\'}; __repterm_ssh_prev_debug=${__repterm_ssh_prev_debug%\\'}; __repterm_ssh_preexec() { if [ -n \"$__repterm_ssh_prev_debug\" ]; then eval \"$__repterm_ssh_prev_debug\"; fi; if [ \"$__repterm_ssh_in_prompt\" = 1 ]; then return; fi; if [ \"$__repterm_ssh_in_command\" = 0 ]; then __repterm_ssh_in_command=1; printf '\\033]2;repterm:start;%s\\007' \"$BASH_COMMAND\"; fi; }; __repterm_ssh_precmd() { __repterm_ssh_last_status=$?; __repterm_ssh_in_prompt=1; if [ \"$__repterm_ssh_in_command\" = 1 ]; then __repterm_ssh_in_command=0; printf '\\033]2;repterm:finish;%s\\007\\033]2;repterm:cwd;%s\\007' \"$__repterm_ssh_last_status\" \"$PWD\"; fi; return \"$__repterm_ssh_last_status\"; }; __repterm_ssh_prompt_done() { __repterm_ssh_in_prompt=0; return \"$__repterm_ssh_last_status\"; }; if [[ \"$(declare -p PROMPT_COMMAND 2>/dev/null)\" == \"declare -a\"* ]]; then PROMPT_COMMAND=(__repterm_ssh_precmd \"${PROMPT_COMMAND[@]}\" __repterm_ssh_prompt_done); else PROMPT_COMMAND=\"__repterm_ssh_precmd\"$'\\n'\"${PROMPT_COMMAND}\"$'\\n\\n'__repterm_ssh_prompt_done; fi; __repterm_ssh_in_command=1; trap '__repterm_ssh_preexec' DEBUG\n"
                .to_owned(),
        ),
        "zsh" => Some(
            " __repterm_ssh_preexec() { printf '\\033]2;repterm:start;%s\\007' \"$1\"; }; __repterm_ssh_precmd() { local __repterm_ssh_status=$?; printf '\\033]2;repterm:finish;%s\\007\\033]2;repterm:cwd;%s\\007' \"$__repterm_ssh_status\" \"$PWD\"; }; preexec_functions+=(__repterm_ssh_preexec); precmd_functions+=(__repterm_ssh_precmd)\n"
                .to_owned(),
        ),
        "fish" => Some(
            " set -g __repterm_ssh_ready 1; function __repterm_ssh_preexec --on-event fish_preexec; printf '\\033]2;repterm:start;%s\\007' $argv[1]; end; function __repterm_ssh_postexec --on-event fish_postexec; set -l __repterm_ssh_status $status; printf '\\033]2;repterm:finish;%s\\007\\033]2;repterm:cwd;%s\\007' $__repterm_ssh_status $PWD; end\n"
                .to_owned(),
        ),
        _ => None,
    }
}

/// Parses a title emitted by the remote marker channel.
pub fn parse_title_marker(title: &str) -> Option<RemoteMarker> {
    if title.len() > MAX_MARKER_TITLE {
        return None;
    }
    let rest = title.trim_end().strip_prefix(TITLE_MARKER_PREFIX)?;
    let (kind, value) = rest.split_once([':', ';'])?;
    match kind {
        "shell" => Some(RemoteMarker::Shell(sanitize_marker_text(value))),
        "start" => Some(RemoteMarker::Started(sanitize_marker_text(value))),
        "finish" => Some(RemoteMarker::Finished(value.trim().parse::<i32>().ok())),
        "cwd" => Some(RemoteMarker::Cwd(sanitize_marker_text(value))),
        _ => None,
    }
}

#[allow(dead_code)]
pub fn marker_title(marker: &RemoteMarker) -> String {
    match marker {
        RemoteMarker::Shell(shell) => format!("{TITLE_MARKER_PREFIX}shell:{shell}"),
        RemoteMarker::Started(command) => format!("{TITLE_MARKER_PREFIX}start:{command}"),
        RemoteMarker::Finished(code) => format!(
            "{TITLE_MARKER_PREFIX}finish:{}",
            code.map(|code| code.to_string()).unwrap_or_default()
        ),
        RemoteMarker::Cwd(cwd) => format!("{TITLE_MARKER_PREFIX}cwd:{cwd}"),
    }
}

/// Converts a command-block marker into the OSC bytes consumed by the local
/// marker buffer. Directory and shell markers do not open blocks.
pub fn marker_osc_bytes(marker: &RemoteMarker) -> Option<Vec<u8>> {
    match marker {
        RemoteMarker::Started(command) => {
            Some(format!("\x1b]633;C;{}\x07", sanitize_marker_text(command)).into_bytes())
        }
        RemoteMarker::Finished(code) => Some(
            format!(
                "\x1b]633;D;{}\x07",
                code.map(|code| code.to_string()).unwrap_or_default()
            )
            .into_bytes(),
        ),
        RemoteMarker::Shell(_) | RemoteMarker::Cwd(_) => None,
    }
}

/// Extracts a remote working directory from a normal shell title such as
/// `user@host:~/src`. Remote paths are kept as text and never treated as local
/// directories.
pub fn remote_cwd_from_title(title: &str) -> Option<String> {
    let title = title.trim();
    let path = if let Some((_, rest)) = title.split_once('@') {
        rest.split_once(':').map(|(_, path)| path.trim())?
    } else if title.starts_with('/') || title.starts_with('~') || title == "." {
        title
    } else {
        return None;
    };
    if path.is_empty() {
        None
    } else {
        Some(sanitize_marker_text(path))
    }
}

/// User-facing disconnect text for a remote pane. Exit code 255 is OpenSSH's
/// own failure code (authentication, host key, network); other codes come from
/// the remote command or shell exiting normally.
pub fn disconnect_label(host: &str, code: Option<i32>) -> String {
    match code {
        Some(255) => format!("{host} (SSH connection failed)"),
        Some(code) => format!("{host} (disconnected, exit {code})"),
        None => format!("{host} (disconnected)"),
    }
}

fn shell_name(shell: &str) -> &str {
    shell.rsplit('/').next().unwrap_or(shell)
}

fn strip_comment(line: &str) -> &str {
    // A '#' inside a double-quoted value is data, not a comment starter:
    // OpenSSH keeps it, so an IdentityFile or RemoteCommand may contain it.
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..index],
            _ => {}
        }
    }
    line
}

fn split_option(line: &str) -> Option<(&str, &str)> {
    if let Some((key, value)) = line.split_once('=') {
        let key = key.trim();
        if !key.is_empty() && !key.contains(char::is_whitespace) {
            return Some((key, unquote(value)));
        }
    }
    let mut parts = line.splitn(2, char::is_whitespace);
    let key = parts.next()?.trim();
    if key.is_empty() {
        return None;
    }
    Some((key, unquote(parts.next().unwrap_or(""))))
}

fn unquote(value: &str) -> &str {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'\'' && last == b'\'') || (first == b'"' && last == b'"') {
            return &value[1..value.len() - 1];
        }
    }
    value
}

fn selectable_alias(alias: &str) -> bool {
    !alias.is_empty()
        && !alias
            .chars()
            .any(|ch| matches!(ch, '*' | '?' | '!' | '[' | ']'))
        && validate_alias(alias).is_ok()
}

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn expand_host_placeholders(value: &str, alias: &str) -> String {
    value
        .replace("%h", alias)
        .replace("%n", alias)
        .replace("%%", "%")
}

fn expand_home(value: String) -> String {
    if let Some(rest) = value.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(rest)
                .to_string_lossy()
                .into_owned();
        }
    }
    value
}

/// OSC titles cannot carry control bytes safely. Replace them so a remote
/// process cannot inject an extra terminal sequence through the marker file.
fn sanitize_marker_text(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_concrete_hosts_and_ignores_wildcards() {
        let hosts = parse_config(
            r#"
# global defaults are not selectable hosts
User global
Host *
  User ignored

Host prod
  HostName prod.example.com
  User deploy
  Port 2222
  IdentityFile ~/.ssh/prod_ed25519
  RemoteCommand tmux attach

Host staging backup
  hostname = stage.example.com
  user = admin
"#,
        );
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].alias, "prod");
        assert_eq!(hosts[0].host_name, "prod.example.com");
        assert_eq!(hosts[0].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[0].port, Some(2222));
        assert_eq!(hosts[0].remote_command.as_deref(), Some("tmux attach"));
        assert_eq!(hosts[1].alias, "staging");
        assert_eq!(hosts[1].host_name, "stage.example.com");
        assert_eq!(hosts[1].user.as_deref(), Some("admin"));
        assert_eq!(hosts[2].alias, "backup");
        assert_eq!(hosts[2].host_name, "stage.example.com");
        assert_eq!(hosts[2].user.as_deref(), Some("admin"));
        assert_eq!(hosts[0].label(), "deploy@prod.example.com:2222");
    }

    #[test]
    fn only_concrete_top_level_hosts_are_listed() {
        let hosts = parse_config(
            "Include config.d/*\nHost *\n User global\nHost real\n HostName real.example.com\n",
        );
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].alias, "real");
        assert_eq!(hosts[0].host_name, "real.example.com");
        // Global and `Host *` defaults are left to OpenSSH.
        assert_eq!(hosts[0].user, None);
        assert!(!hosts.iter().any(|host| host.alias == "*"));
    }

    #[test]
    fn authentication_prompts_are_detected_on_the_cursor_line() {
        assert!(is_auth_prompt("deploy@prod's password: "));
        assert!(is_auth_prompt(
            "Enter passphrase for key '/home/u/.ssh/id':"
        ));
        assert!(is_auth_prompt(
            "Are you sure you want to continue connecting (yes/no/[fingerprint])?"
        ));
        assert!(is_auth_prompt(
            "The authenticity of host 'prod' can't be established."
        ));
        // Localized OpenSSH prompts must defer the probe too.
        assert!(is_auth_prompt("deploy@prod mot de passe : "));
        assert!(is_auth_prompt("Passwort: "));
        assert!(is_auth_prompt("contraseña: "));
        assert!(is_auth_prompt("digite a senha: "));
        assert!(is_auth_prompt("wachtwoord: "));
        assert!(is_auth_prompt("hasło: "));
        assert!(is_auth_prompt("пароль: "));
        assert!(!is_auth_prompt("deploy@prod:~/src$ "));
        assert!(!is_auth_prompt("Authenticated to prod."));
    }

    #[test]
    fn strip_comment_ignores_hashes_inside_quotes() {
        assert_eq!(strip_comment("Host prod # production"), "Host prod ");
        assert_eq!(strip_comment("# full-line comment"), "");
        assert_eq!(
            strip_comment(r#"IdentityFile "~/keys/#prod/id" # mine"#),
            r#"IdentityFile "~/keys/#prod/id" "#
        );
        assert_eq!(
            strip_comment(r##"RemoteCommand "echo \"#hi\"" # trailing"##),
            r##"RemoteCommand "echo \"#hi\"" "##
        );
    }

    #[test]
    fn host_options_are_case_insensitive_and_expand_placeholders() {
        let hosts = parse_config(
            "Host jump\n hOsTnAmE %h.internal\n uSeR bob\n IdentityFile '~/.ssh/id jump'\n",
        );
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].host_name, "jump.internal");
        assert_eq!(hosts[0].user.as_deref(), Some("bob"));
        assert!(hosts[0]
            .identity_file
            .as_deref()
            .is_some_and(|path| path.ends_with(".ssh/id jump")));
    }

    #[test]
    fn repeated_aliases_keep_first_values_and_fill_missing_ones() {
        let hosts = parse_config(
            "Host prod\n User first\nHost prod\n User second\n HostName later.example.com\n",
        );
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].user.as_deref(), Some("first"));
        assert_eq!(hosts[0].host_name, "later.example.com");
    }

    #[test]
    fn startup_command_stays_one_argument_and_target_cannot_be_an_option() {
        let args = ssh_args("prod", Some("cd /srv && sudo -n true")).unwrap();
        assert_eq!(
            args,
            vec![
                "-t".to_owned(),
                "-o".to_owned(),
                "RemoteCommand=none".to_owned(),
                "prod".to_owned(),
                "cd /srv && sudo -n true".to_owned()
            ]
        );
        assert_eq!(
            ssh_args("prod", None).unwrap(),
            vec!["-t", "-o", "RemoteCommand=none", "prod"]
        );
        assert_eq!(ssh_args("", None), Err(SshError::Empty));
        assert_eq!(
            ssh_args("-oProxyCommand=x", None),
            Err(SshError::OptionLike)
        );
        assert_eq!(
            ssh_args("prod", Some("-oProxyCommand=touch /tmp/pwned")),
            Err(SshError::OptionLike)
        );
        assert_eq!(ssh_args("host name", None), Err(SshError::Invalid));
    }

    #[test]
    fn command_preview_quotes_values_without_changing_arguments() {
        assert_eq!(
            command_line("prod", None),
            "ssh -t -o RemoteCommand=none prod"
        );
        assert_eq!(
            command_line("prod", Some("echo 'hi there'")),
            "ssh -t -o RemoteCommand=none prod 'echo '\\''hi there'\\'''"
        );
        assert_eq!(shell_quote_arg("safe/path"), "safe/path");
        assert_eq!(shell_quote_arg("two words"), "'two words'");
    }

    #[test]
    fn title_markers_round_trip_and_become_local_osc_markers() {
        let start = RemoteMarker::Started("cargo test".to_owned());
        let finish = RemoteMarker::Finished(Some(1));
        assert_eq!(
            parse_title_marker(&marker_title(&start)),
            Some(start.clone())
        );
        assert_eq!(
            parse_title_marker(&marker_title(&finish)),
            Some(finish.clone())
        );
        assert_eq!(
            parse_title_marker("repterm:cwd:/srv/app"),
            Some(RemoteMarker::Cwd("/srv/app".to_owned()))
        );
        assert_eq!(
            parse_title_marker("repterm:shell:/bin/zsh"),
            Some(RemoteMarker::Shell("/bin/zsh".to_owned()))
        );
        // The probe and prompt hooks emit semicolon-separated titles.
        assert_eq!(
            parse_title_marker("repterm:shell;/bin/bash"),
            Some(RemoteMarker::Shell("/bin/bash".to_owned()))
        );
        assert_eq!(
            parse_title_marker("repterm:start;cargo test"),
            Some(RemoteMarker::Started("cargo test".to_owned()))
        );
        assert_eq!(
            parse_title_marker("repterm:finish;1"),
            Some(RemoteMarker::Finished(Some(1)))
        );
        assert_eq!(
            parse_title_marker("repterm:cwd;/srv/app"),
            Some(RemoteMarker::Cwd("/srv/app".to_owned()))
        );
        assert_eq!(parse_title_marker("vim"), None);

        assert_eq!(
            marker_osc_bytes(&start).unwrap(),
            b"\x1b]633;C;cargo test\x07"
        );
        assert_eq!(marker_osc_bytes(&finish).unwrap(), b"\x1b]633;D;1\x07");
    }

    #[test]
    fn marker_text_cannot_inject_a_second_osc_sequence() {
        let bytes = marker_osc_bytes(&RemoteMarker::Started(
            "echo ok\x07\x1b]2;pwned\x07".to_owned(),
        ))
        .unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(text.matches('\x07').count(), 1);
        assert_eq!(text.matches('\x1b').count(), 1);
    }

    #[test]
    fn remote_cwd_is_read_from_prompt_titles_without_local_path_checks() {
        assert_eq!(
            remote_cwd_from_title("deploy@prod:~/src/app").as_deref(),
            Some("~/src/app")
        );
        assert_eq!(
            remote_cwd_from_title("/srv/app").as_deref(),
            Some("/srv/app")
        );
        assert_eq!(remote_cwd_from_title("cargo test"), None);
    }

    #[test]
    fn setup_hooks_exist_for_supported_shells_only() {
        for shell in ["/bin/bash", "/usr/bin/zsh", "/usr/bin/fish"] {
            let setup = remote_marker_setup_command(shell).expect(shell);
            assert!(setup.contains("repterm:start"));
            assert!(setup.contains("repterm:finish"));
            assert!(setup.contains("repterm:cwd"));
        }
        assert!(remote_marker_setup_command("/bin/sh").is_none());
        assert!(remote_probe_command().contains("repterm:shell"));
    }

    #[test]
    fn emitted_probe_and_hook_markers_parse() {
        let probe = remote_probe_command();
        assert!(probe.contains("repterm:shell;%s"));
        assert_eq!(
            parse_title_marker("repterm:shell;/bin/bash"),
            Some(RemoteMarker::Shell("/bin/bash".to_owned()))
        );

        for shell in ["/bin/bash", "/usr/bin/zsh", "/usr/bin/fish"] {
            let setup = remote_marker_setup_command(shell).expect(shell);
            assert!(setup.contains("repterm:start;%s"));
            assert!(setup.contains("repterm:finish;%s"));
            assert!(setup.contains("repterm:cwd;%s"));
        }
        assert_eq!(
            parse_title_marker("repterm:start;cargo test"),
            Some(RemoteMarker::Started("cargo test".to_owned()))
        );
        assert_eq!(
            parse_title_marker("repterm:finish;0"),
            Some(RemoteMarker::Finished(Some(0)))
        );
        assert_eq!(
            parse_title_marker("repterm:cwd;/srv/app"),
            Some(RemoteMarker::Cwd("/srv/app".to_owned()))
        );
    }

    #[test]
    fn connection_failures_have_a_clear_label() {
        assert_eq!(
            disconnect_label("prod", Some(255)),
            "prod (SSH connection failed)"
        );
        assert_eq!(
            disconnect_label("prod", Some(0)),
            "prod (disconnected, exit 0)"
        );
        assert_eq!(disconnect_label("prod", None), "prod (disconnected)");
    }

    #[test]
    fn missing_config_loads_as_an_empty_host_list() {
        let dir =
            std::env::temp_dir().join(format!("repterm-ssh-config-missing-{}", std::process::id()));
        let path = dir.join("config");
        assert!(load_config_from(&path).unwrap().is_empty());
    }
}
