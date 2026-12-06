use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

use crate::tabs::SplitAxis;

pub const DEFAULT_WORKSPACE: &str = "default";
pub const SESSION_VERSION: u32 = 1;
const HISTORY_LIMIT: usize = 20;

/// Persisted layout for every workspace. Autosaves mark `clean_exit` false so a
/// launch can tell a crash from a normal quit. Command history is not persisted;
/// only the layout, directories and titles are stored.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SessionState {
    pub version: u32,
    pub clean_exit: bool,
    pub active_workspace: String,
    pub workspaces: BTreeMap<String, Workspace>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            clean_exit: false,
            active_workspace: DEFAULT_WORKSPACE.to_owned(),
            workspaces: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Workspace {
    pub tabs: Vec<TabSnapshot>,
    pub active_tab: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TabSnapshot {
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub panes: Vec<PaneSnapshot>,
    pub split: SplitAxis,
    pub active_pane: usize,
    /// Commands are never persisted; kept only so older snapshots still parse.
    #[serde(skip)]
    pub history_tail: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PaneSnapshot {
    pub cwd: Option<String>,
    pub title: Option<String>,
}

impl SessionState {
    pub fn new() -> Self {
        Self {
            version: SESSION_VERSION,
            active_workspace: DEFAULT_WORKSPACE.to_owned(),
            ..Self::default()
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }

        // Write next to the target and rename so a crash mid-write never leaves
        // a truncated or malformed sessions.json behind. The temp name includes
        // the process id and a sequence so concurrent instances never share or
        // interleave the same temp file.
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), sequence));
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            serde_json::to_writer_pretty(file, self).map_err(std::io::Error::other)?;
        }
        #[cfg(not(unix))]
        {
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)?;
            serde_json::to_writer_pretty(file, self).map_err(std::io::Error::other)?;
        }
        std::fs::rename(tmp, path)
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&session_path())
    }
}

/// `$XDG_DATA_HOME/repterm`, falling back to `~/.local/share/repterm`.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("repterm")
}

/// The session snapshot path, `~/.local/share/repterm/sessions.json` by default.
pub fn session_path() -> PathBuf {
    data_dir().join("sessions.json")
}

/// Reads a snapshot. Missing, unreadable or malformed files are treated as no
/// saved session so a broken file never blocks startup.
pub fn load_from(path: &Path) -> Option<SessionState> {
    let file = std::fs::File::open(path).ok()?;
    serde_json::from_reader(file).ok()
}

pub fn load() -> Option<SessionState> {
    load_from(&session_path())
}

pub fn clear_from(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub fn clear() -> std::io::Result<()> {
    clear_from(&session_path())
}

/// A crash is an autosaved snapshot that never got its normal-exit marker and
/// that still has at least one tab worth restoring.
pub fn needs_recovery(state: &SessionState) -> bool {
    !state.clean_exit
        && state
            .workspaces
            .values()
            .any(|workspace| !workspace.tabs.is_empty())
}

/// Parses `--workspace NAME` and `--workspace=NAME`, ignoring empty or flag-like
/// values. Unknown flags are left to the platform launcher.
pub fn workspace_from_args<I, S>(args: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg.as_ref();
        if let Some(value) = arg.strip_prefix("--workspace=") {
            return valid_workspace(value);
        }
        if arg == "--workspace" {
            return args
                .next()
                .and_then(|value| valid_workspace(value.as_ref()));
        }
    }
    None
}

fn valid_workspace(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && !value.starts_with('-')).then(|| value.to_owned())
}

/// Sanitizes history read from older snapshots; new snapshots never write
/// commands. Lines that may carry secrets are dropped conservatively.
pub fn sanitize_history<I, S>(lines: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut tail = Vec::new();
    for line in lines {
        let line = line.as_ref().trim();
        if line.is_empty() || contains_secret(line) {
            continue;
        }
        if tail.iter().any(|kept| kept == line) {
            continue;
        }
        tail.push(line.to_owned());
        if tail.len() == HISTORY_LIMIT {
            break;
        }
    }
    tail
}

/// Matches whole credential names and common token prefixes. This errs on the
/// side of dropping a harmless line such as `monkey` rather than saving a key.
pub fn contains_secret(text: &str) -> bool {
    let upper = text.to_ascii_uppercase();
    let lower = text.to_ascii_lowercase();
    upper.contains("TOKEN")
        || upper.contains("SECRET")
        || upper.contains("KEY")
        || upper.contains("PASSWORD")
        || upper.contains("PASSWD")
        || lower.contains("sk-")
        || lower.contains("akia")
        || lower.contains("xox")
        || lower.contains("glpat-")
        || lower.contains("npm_")
        || lower.contains("bearer ")
        || lower.contains("database_url")
        || lower.contains("ghp_")
        || lower.contains("github_pat_")
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "repterm-session-test-{}-{}",
            name,
            std::process::id()
        ))
    }

    #[test]
    fn session_roundtrip_keeps_layout_and_workspace() {
        let dir = temp_path("roundtrip");
        let path = dir.join("sessions.json");
        let mut state = SessionState::new();
        state.clean_exit = true;
        state.workspaces.insert(
            "backend".to_owned(),
            Workspace {
                tabs: vec![TabSnapshot {
                    cwd: Some("/tmp/backend".to_owned()),
                    title: Some("backend".to_owned()),
                    panes: vec![PaneSnapshot {
                        cwd: Some("/tmp/backend".to_owned()),
                        title: Some("~/backend".to_owned()),
                    }],
                    split: SplitAxis::Horizontal,
                    active_pane: 0,
                    history_tail: vec!["cargo test".to_owned()],
                }],
                active_tab: 0,
            },
        );
        state.active_workspace = "backend".to_owned();

        state.save_to(&path).unwrap();
        let loaded = load_from(&path).unwrap();

        let mut expected = state.clone();
        expected.workspaces.get_mut("backend").unwrap().tabs[0]
            .history_tail
            .clear();
        assert_eq!(loaded, expected);
        assert!(loaded.workspaces["backend"].tabs[0].history_tail.is_empty());
        assert_eq!(
            loaded.workspaces["backend"].tabs[0].split,
            SplitAxis::Horizontal
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn malformed_snapshot_is_treated_as_missing() {
        let dir = temp_path("malformed");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sessions.json");
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(load_from(&path), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn secrets_are_never_written_to_disk() {
        let dir = temp_path("secrets");
        let path = dir.join("sessions.json");
        let mut state = SessionState::new();
        state.clean_exit = true;
        state.workspaces.insert(
            DEFAULT_WORKSPACE.to_owned(),
            Workspace {
                tabs: vec![TabSnapshot {
                    history_tail: vec![
                        "cargo test".to_owned(),
                        "AWS_SECRET=xxx".to_owned(),
                        "GITHUB_TOKEN=abc".to_owned(),
                        "export API_KEY=123".to_owned(),
                        "ghp_notatoken".to_owned(),
                    ],
                    ..TabSnapshot::default()
                }],
                active_tab: 0,
            },
        );

        state.save_to(&path).unwrap();
        let json = std::fs::read_to_string(&path).unwrap();

        assert!(!json.contains("history_tail"));
        assert!(!json.contains("cargo test"));
        assert!(!json.contains("AWS_SECRET"));
        assert!(!json.contains("GITHUB_TOKEN"));
        assert!(!json.contains("API_KEY"));
        assert!(!json.contains("ghp_"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn secret_filter_catches_common_credential_names() {
        for line in [
            "AWS_SECRET=xxx",
            "GITHUB_TOKEN=abc",
            "ghp_abcdef",
            "password=hunter2",
            "my_api_key=1",
            "SSH_KEY=1",
            "PRIVATE_KEY",
            "github_pat_123",
            "curl -H \"Authorization: Bearer sk-proj-abc\"",
            "AKIAIOSFODNN7EXAMPLE",
            "xoxb-1234567890",
            "glpat-abcdef",
            "npm_abcdef",
            "DATABASE_URL=postgres://user:pass@host/db",
        ] {
            assert!(contains_secret(line), "{line} should be filtered");
        }
        assert!(!contains_secret("cargo build --release"));
        assert!(!contains_secret("git commit -m fix"));
    }

    #[test]
    fn history_tail_is_trimmed_deduplicated_and_capped() {
        let tail = sanitize_history([
            " a ", "a", "", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o",
            "p", "q", "r", "s", "t",
        ]);
        assert_eq!(tail[0], "a");
        assert_eq!(tail[1], "b");
        assert_eq!(tail.len(), HISTORY_LIMIT);
        assert_eq!(tail.last().map(String::as_str), Some("t"));
    }

    #[test]
    fn only_unclean_snapshots_with_tabs_need_recovery() {
        let mut state = SessionState::new();
        assert!(!needs_recovery(&state));
        state.workspaces.insert(
            DEFAULT_WORKSPACE.to_owned(),
            Workspace {
                tabs: vec![TabSnapshot::default()],
                active_tab: 0,
            },
        );
        assert!(needs_recovery(&state));
        state.clean_exit = true;
        assert!(!needs_recovery(&state));
    }

    #[test]
    fn workspace_flag_accepts_both_forms() {
        assert_eq!(
            workspace_from_args(["--workspace", "backend"]),
            Some("backend".to_owned())
        );
        assert_eq!(
            workspace_from_args(["--workspace=frontend"]),
            Some("frontend".to_owned())
        );
        assert_eq!(
            workspace_from_args(["ignored", "--workspace", " backend "]),
            Some("backend".to_owned())
        );
        assert_eq!(workspace_from_args(["--workspace", "--help"]), None);
        assert_eq!(workspace_from_args(["--workspace="]), None);
        assert_eq!(workspace_from_args(Vec::<String>::new()), None);
    }

    #[test]
    fn clear_ignores_a_missing_file() {
        let dir = temp_path("clear");
        let path = dir.join("sessions.json");
        clear_from(&path).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "{}").unwrap();
        clear_from(&path).unwrap();
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
