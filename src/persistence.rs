use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

use crate::tabs::{PaneTree, SplitAxis, MAX_PANES};

pub const DEFAULT_WORKSPACE: &str = "default";
pub const SESSION_VERSION: u32 = 2;
/// Versions 0 (files written before `version` existed) and 1 share the legacy
/// single-axis tab layout and are migrated to [`SESSION_VERSION`] on load.
pub const MIN_SUPPORTED_SESSION_VERSION: u32 = 0;

/// One readable problem found while loading saved workspace files. `message`
/// explains the outcome and includes any recovery-copy path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionWarning {
    pub path: PathBuf,
    pub message: String,
}

impl std::fmt::Display for SessionWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

/// Result of loading saved workspaces. Warnings are returned separately from
/// the optional state so an unrestorable file is still reported when no other
/// valid workspace exists.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionLoadReport {
    pub state: Option<SessionState>,
    pub warnings: Vec<SessionWarning>,
}

/// In-memory view of the saved workspaces. Each workspace is stored in its own
/// file so two instances started with different `--workspace` names never
/// overwrite each other. `clean` records the per-workspace normal-exit marker
/// used for crash detection.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionState {
    pub version: u32,
    pub active_workspace: String,
    pub workspaces: BTreeMap<String, Workspace>,
    pub clean: BTreeMap<String, bool>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            active_workspace: DEFAULT_WORKSPACE.to_owned(),
            workspaces: BTreeMap::new(),
            clean: BTreeMap::new(),
        }
    }
}

impl SessionState {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Workspace {
    pub tabs: Vec<TabSnapshot>,
    pub active_tab: usize,
}

impl Workspace {
    /// Drops titles and directories that look like they may carry credentials.
    /// Applied on save as well as in `App::snapshot_workspace` so any caller
    /// writing a workspace file gets the same filtering.
    fn sanitize(&mut self) {
        for tab in &mut self.tabs {
            tab.cwd = tab.cwd.take().filter(|cwd| !contains_secret(cwd));
            tab.title = tab.title.take().filter(|title| !contains_secret(title));
            for pane in &mut tab.panes {
                pane.cwd = pane.cwd.take().filter(|cwd| !contains_secret(cwd));
                pane.title = pane.title.take().filter(|title| !contains_secret(title));
                pane.bookmarks.retain_mut(|bookmark| {
                    if contains_secret(&bookmark.command)
                        || bookmark.cwd.as_deref().is_some_and(contains_secret)
                    {
                        return false;
                    }
                    // Bookmarks are the only block data written to disk, and
                    // captured output can contain credentials that the command
                    // itself does not reveal (private keys, exported env, ...).
                    // Keep bookmark metadata and drop the raw output entirely
                    // instead of relying on a heuristic after the fact.
                    bookmark.output.clear();
                    bookmark.output_lines = 0;
                    true
                });
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TabSnapshot {
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub panes: Vec<PaneSnapshot>,
    /// Split tree referencing indices into `panes`. Version 1 snapshots had
    /// only `split`; they are migrated on load before reaching this struct.
    pub layout: PaneTree,
    pub active_pane: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PaneSnapshot {
    pub cwd: Option<String>,
    pub title: Option<String>,
    /// SSH host metadata so a remote pane is restored as remote, never as a
    /// local shell in the remote path. Startup commands are not persisted.
    pub remote: Option<crate::ssh::RemoteSession>,
    /// Optional opt-in live tmux session identity. Layout snapshots remain
    /// usable without it; restore only attaches when live sessions are enabled
    /// and the name belongs to the current user.
    pub live_session: Option<crate::live_session::LiveSession>,
    /// Command blocks are intentionally not persisted; only bookmarks are.
    pub bookmarks: Vec<crate::blocks::CommandBlock>,
}

/// On-disk format for a single workspace. The name is stored next to the
/// layout so the encoded file name never has to be decoded.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
struct WorkspaceFile {
    version: u32,
    name: String,
    clean_exit: bool,
    workspace: Workspace,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct StoredWorkspaceFile {
    version: u32,
    name: String,
    clean_exit: bool,
    workspace: serde_json::Value,
}

/// Version 1 tab snapshot before mixed split trees. Kept read-only so older
/// workspace files migrate to the v2 `layout` tree on load.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct LegacyTabSnapshot {
    cwd: Option<String>,
    title: Option<String>,
    panes: Vec<PaneSnapshot>,
    split: SplitAxis,
    active_pane: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct LegacyWorkspace {
    tabs: Vec<LegacyTabSnapshot>,
    active_tab: usize,
}

impl LegacyWorkspace {
    fn migrate(self) -> Workspace {
        let tabs = self
            .tabs
            .into_iter()
            .map(|tab| {
                let mut panes = tab.panes;
                panes.truncate(MAX_PANES);
                let layout = PaneTree::even_split(tab.split, panes.len());
                TabSnapshot {
                    cwd: tab.cwd,
                    title: tab.title,
                    active_pane: tab.active_pane.min(panes.len().saturating_sub(1)),
                    panes,
                    layout,
                }
            })
            .collect();
        Workspace {
            tabs,
            active_tab: self.active_tab,
        }
    }
}

#[derive(Debug)]
struct ParsedWorkspaceFile {
    name: String,
    clean_exit: bool,
    workspace: Workspace,
}

#[derive(Debug)]
enum SessionFileProblem {
    InvalidJson(String),
    EmptyName,
    UnsupportedVersion(u32),
    InvalidWorkspace { version: u32, error: String },
}

impl std::fmt::Display for SessionFileProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidJson(error) => write!(f, "invalid session JSON: {error}"),
            Self::EmptyName => write!(f, "saved workspace has no name"),
            Self::UnsupportedVersion(version) if *version > SESSION_VERSION => write!(
                f,
                "unsupported newer session version {version} (this build supports up to version {SESSION_VERSION})"
            ),
            Self::UnsupportedVersion(version) => write!(
                f,
                "unsupported session version {version} (supported versions are {MIN_SUPPORTED_SESSION_VERSION}..={SESSION_VERSION})"
            ),
            Self::InvalidWorkspace { version, error } => {
                write!(f, "invalid version {version} session workspace: {error}")
            }
        }
    }
}

/// Validates the stored version and migrates every supported older schema to
/// the current [`Workspace`] shape. Unknown/newer versions are rejected before
/// attempting to deserialize their possibly changed layout.
fn parse_workspace_bytes(bytes: &[u8]) -> Result<ParsedWorkspaceFile, SessionFileProblem> {
    let stored: StoredWorkspaceFile = serde_json::from_slice(bytes)
        .map_err(|error| SessionFileProblem::InvalidJson(error.to_string()))?;
    if !(MIN_SUPPORTED_SESSION_VERSION..=SESSION_VERSION).contains(&stored.version) {
        return Err(SessionFileProblem::UnsupportedVersion(stored.version));
    }
    let name = stored.name.trim();
    if name.is_empty() {
        return Err(SessionFileProblem::EmptyName);
    }
    let workspace = match stored.version {
        // Version 0 predates `version` and uses the same legacy single-axis
        // layout as version 1. Both migrate deterministically to the split
        // tree while preserving workspace, pane, bookmark and clean-exit data.
        0 | 1 => serde_json::from_value::<LegacyWorkspace>(stored.workspace)
            .map(LegacyWorkspace::migrate)
            .map_err(|error| SessionFileProblem::InvalidWorkspace {
                version: stored.version,
                error: error.to_string(),
            })?,
        SESSION_VERSION => {
            serde_json::from_value::<Workspace>(stored.workspace).map_err(|error| {
                SessionFileProblem::InvalidWorkspace {
                    version: stored.version,
                    error: error.to_string(),
                }
            })?
        }
        version => return Err(SessionFileProblem::UnsupportedVersion(version)),
    };
    Ok(ParsedWorkspaceFile {
        name: name.to_owned(),
        clean_exit: stored.clean_exit,
        workspace,
    })
}

/// Keeps a byte-for-byte recovery copy beside an unreadable workspace file.
/// An identical existing backup is reused; a different one gets a suffix so
/// earlier recovery data is never overwritten.
fn preserve_recovery_copy(path: &Path) -> std::io::Result<PathBuf> {
    let original = std::fs::read(path)?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "workspace.json".to_owned());
    let base_name = format!("{file_name}.bak");
    let mut candidate = path.with_file_name(&base_name);
    let mut suffix = 1u32;
    loop {
        match std::fs::read(&candidate) {
            Ok(existing) if existing == original => return Ok(candidate),
            Ok(_) => {
                candidate = path.with_file_name(format!("{base_name}.{suffix}"));
                suffix += 1;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::copy(path, &candidate)?;
                return Ok(candidate);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Refuses to overwrite an existing session file this build cannot load, so a
/// newer or corrupt file stays recoverable instead of being silently replaced
/// by the next autosave.
fn ensure_existing_file_is_writable(path: &Path) -> std::io::Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    match parse_workspace_bytes(&bytes) {
        Ok(_) => Ok(()),
        Err(problem) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "refusing to overwrite saved workspace {} ({problem}); the existing file was preserved",
                path.display()
            ),
        )),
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

fn workspaces_dir_in(dir: &Path) -> PathBuf {
    dir.join("workspaces")
}

fn workspace_file_in(dir: &Path, name: &str) -> PathBuf {
    workspaces_dir_in(dir).join(format!("{}.json", workspace_key(name)))
}

fn workspace_lock_in(dir: &Path, name: &str) -> PathBuf {
    workspaces_dir_in(dir).join(format!("{}.lock", workspace_key(name)))
}

/// Keeps file names distinct even on case-insensitive filesystems. The encoded
/// name stays readable, while the hash makes `Backend` and `backend` separate
/// files.
fn workspace_key(name: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{}-{hash:016x}", encode_name(name))
}

fn active_file_in(dir: &Path) -> PathBuf {
    dir.join("active_workspace")
}

fn legacy_session_file_in(dir: &Path) -> PathBuf {
    dir.join("sessions.json")
}

/// Encodes a workspace name into a single safe path segment. Percent-encoding
/// keeps distinct names distinct without relying on lossy slugification.
fn encode_name(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for byte in name.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    if encoded.is_empty() {
        encoded.push_str("%00");
    }
    encoded
}

/// Loads every saved workspace. Returns `None` when nothing has been saved yet.
// Kept public for integration tests; the GUI startup uses `load_report` so it
// can surface warnings even when no workspace could be restored.
#[allow(dead_code)]
pub fn load() -> Option<SessionState> {
    load_report().state
}

/// Loads saved workspaces and returns diagnostics for files that could not be
/// restored, even when no valid workspace remains.
pub fn load_report() -> SessionLoadReport {
    load_report_in(&data_dir())
}

#[cfg(test)]
fn load_in(dir: &Path) -> Option<SessionState> {
    load_report_in(dir).state
}

fn load_report_in(dir: &Path) -> SessionLoadReport {
    let mut workspaces = BTreeMap::new();
    let mut clean = BTreeMap::new();
    let mut warnings = Vec::new();
    let Ok(entries) = std::fs::read_dir(workspaces_dir_in(dir)) else {
        return SessionLoadReport::default();
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                let message = format!(
                    "could not read saved workspace: {error}; the file was preserved and will not be overwritten"
                );
                warnings.push(SessionWarning { path, message });
                continue;
            }
        };
        match parse_workspace_bytes(&bytes) {
            Ok(parsed) => {
                clean.insert(parsed.name.clone(), parsed.clean_exit);
                workspaces.insert(parsed.name, parsed.workspace);
            }
            Err(problem) => {
                let recovery = match preserve_recovery_copy(&path) {
                    Ok(backup) => format!("; recovery copy kept at {}", backup.display()),
                    Err(error) => format!("; could not create recovery copy: {error}"),
                };
                let message = format!(
                    "{problem}{recovery}; the file was preserved and will not be overwritten"
                );
                warnings.push(SessionWarning { path, message });
            }
        }
    }
    for warning in &warnings {
        log::warn!("session warning: {warning}");
    }
    if workspaces.is_empty() {
        return SessionLoadReport {
            state: None,
            warnings,
        };
    }

    let marked = std::fs::read_to_string(active_file_in(dir))
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());
    let active_workspace = marked
        .filter(|name| workspaces.contains_key(name))
        .or_else(|| workspaces.keys().next().cloned())
        .unwrap_or_else(|| DEFAULT_WORKSPACE.to_owned());
    let state = SessionState {
        version: SESSION_VERSION,
        active_workspace,
        workspaces,
        clean,
    };
    SessionLoadReport {
        state: Some(state),
        warnings,
    }
}

/// Writes one workspace file atomically. Autosaves pass `clean_exit = false`;
/// a normal quit passes `true`.
pub fn save_workspace(name: &str, workspace: &Workspace, clean_exit: bool) -> std::io::Result<()> {
    save_workspace_in(&data_dir(), name, workspace, clean_exit)
}

fn save_workspace_in(
    dir: &Path,
    name: &str,
    workspace: &Workspace,
    clean_exit: bool,
) -> std::io::Result<()> {
    let path = workspace_file_in(dir, name);
    ensure_existing_file_is_writable(&path)?;
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    let mut workspace = workspace.clone();
    workspace.sanitize();
    let stored = WorkspaceFile {
        version: SESSION_VERSION,
        name: name.to_owned(),
        clean_exit,
        workspace,
    };
    write_json(&path, &stored)?;
    Ok(())
}

/// Remembers which workspace a plain `repterm` launch should restore.
pub fn set_active_workspace(name: &str) -> std::io::Result<()> {
    set_active_workspace_in(&data_dir(), name)
}

fn set_active_workspace_in(dir: &Path, name: &str) -> std::io::Result<()> {
    create_private_dir(dir)?;
    let path = active_file_in(dir);
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), sequence));
    std::fs::write(&tmp, name)?;
    std::fs::rename(tmp, path)
}

/// Takes an advisory lock held for as long as this instance owns the
/// workspace. `Ok(None)` means another live repterm instance already holds it,
/// which suppresses crash detection and autosave for this workspace.
pub fn lock_workspace(name: &str) -> std::io::Result<Option<File>> {
    lock_workspace_in(&data_dir(), name)
}

fn lock_workspace_in(dir: &Path, name: &str) -> std::io::Result<Option<File>> {
    let path = workspace_lock_in(dir, name);
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

/// Best-effort check that no live instance holds `name`'s workspace lock.
/// The probe acquires and immediately releases the lock, so it can race with a
/// new instance; callers use it only to avoid killing another instance's
/// sessions.
pub fn workspace_is_unlocked(name: &str) -> bool {
    match lock_workspace(name) {
        Ok(Some(lock)) => {
            drop(lock);
            true
        }
        Ok(None) | Err(_) => false,
    }
}

/// Deletes every saved workspace and the active-workspace marker.
pub fn clear() -> std::io::Result<()> {
    clear_in(&data_dir())
}

fn clear_in(dir: &Path) -> std::io::Result<()> {
    // Keep lock files: they may belong to live instances in other workspaces.
    // Removing a held lock on Windows fails, and on Unix it would let a new
    // instance lock a different inode for the same workspace.
    match std::fs::read_dir(workspaces_dir_in(dir)) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                    continue;
                }
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    for path in [active_file_in(dir), legacy_session_file_in(dir)] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// A crash is an autosaved workspace that never got its normal-exit marker and
/// that still has at least one tab worth restoring. The check is scoped to the
/// workspace being launched so a live instance in another workspace cannot
/// trigger a false crash banner.
pub fn needs_recovery(state: &SessionState, workspace: &str) -> bool {
    !state.clean.get(workspace).copied().unwrap_or(true)
        && state
            .workspaces
            .get(workspace)
            .is_some_and(|workspace| !workspace.tabs.is_empty())
}

fn valid_workspace(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && !value.starts_with('-') && value.len() <= 64 && !contains_secret(value))
        .then(|| value.to_owned())
}

/// Shared workspace-name validation for `--workspace` and the palette.
pub fn valid_workspace_name(value: &str) -> Option<String> {
    valid_workspace(value)
}

/// Matches whole credential names and common token prefixes. This errs on the
/// side of dropping a harmless line such as `monkey` rather than saving a key.
/// Only persisted command/title text and paths go through this; workspace
/// labels are validated separately.
pub fn contains_secret(text: &str) -> bool {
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
}

/// `user:pass@host` in a URL. A colon before `@` is userinfo, not a port.
fn has_userinfo_secret(lower: &str) -> bool {
    lower.match_indices('@').any(|(at, _)| {
        let start = lower[..at]
            .rfind([' ', '\t', '"', '\''])
            .map(|i| i + 1)
            .unwrap_or(0);
        lower[start..at].contains(':')
    })
}

/// `-u user:pass`, `--password secret`, and attached `-pSECRET` forms.
/// A bare `-p` is only a password flag for tools that use it that way.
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
        // Attached `-pSECRET` (mysql). Bare `-p` is a package/port/path flag
        // for most tools, so only treat it as a password for known clients.
        if let Some(value) = part.strip_prefix("-p") {
            if !value.is_empty() {
                return true;
            }
            return matches!(tool, Some("mysql" | "mysqldump" | "psql" | "sshpass"));
        }
    }
    false
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    // Write next to the target and rename so a crash mid-write never leaves a
    // truncated file behind. The temp name includes the process id and a
    // sequence so concurrent instances never share the same temp file.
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
        let mut file = file;
        serde_json::to_writer_pretty(&mut file, value).map_err(std::io::Error::other)?;
        file.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        let mut file = file;
        serde_json::to_writer_pretty(&mut file, value).map_err(std::io::Error::other)?;
        file.sync_all()?;
    }
    std::fs::rename(tmp, path)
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
        let path = std::env::temp_dir().join(format!(
            "repterm-session-test-{}-{}",
            name,
            std::process::id()
        ));
        std::fs::remove_dir_all(&path).ok();
        path
    }

    fn write_fixture(dir: &Path, file_name: &str, contents: &str) -> PathBuf {
        let workspaces = workspaces_dir_in(dir);
        std::fs::create_dir_all(&workspaces).unwrap();
        let path = workspaces.join(file_name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn write_workspace_fixture(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = workspace_file_in(dir, name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn workspace_roundtrip_keeps_layout() {
        let dir = temp_path("roundtrip");
        let workspace = Workspace {
            tabs: vec![TabSnapshot {
                cwd: Some("/tmp/backend".to_owned()),
                title: Some("backend".to_owned()),
                panes: vec![PaneSnapshot {
                    cwd: Some("/tmp/backend".to_owned()),
                    title: Some("~/backend".to_owned()),
                    ..PaneSnapshot::default()
                }],
                layout: PaneTree::pane(0),
                active_pane: 0,
            }],
            active_tab: 0,
        };
        save_workspace_in(&dir, "backend", &workspace, true).unwrap();
        set_active_workspace_in(&dir, "backend").unwrap();

        let loaded = load_in(&dir).unwrap();
        assert_eq!(loaded.active_workspace, "backend");
        assert_eq!(loaded.clean.get("backend"), Some(&true));
        assert_eq!(loaded.workspaces["backend"], workspace);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mixed_split_tree_roundtrips_in_version_two_snapshot() {
        let dir = temp_path("mixed-tree");
        let layout = PaneTree::split(
            SplitAxis::Vertical,
            0.6,
            PaneTree::pane(0),
            PaneTree::split(
                SplitAxis::Horizontal,
                0.35,
                PaneTree::pane(1),
                PaneTree::pane(2),
            ),
        );
        let workspace = Workspace {
            tabs: vec![TabSnapshot {
                panes: vec![
                    PaneSnapshot::default(),
                    PaneSnapshot::default(),
                    PaneSnapshot::default(),
                ],
                layout: layout.clone(),
                active_pane: 1,
                ..TabSnapshot::default()
            }],
            active_tab: 0,
        };
        save_workspace_in(&dir, "mixed", &workspace, true).unwrap();
        let path = workspace_file_in(&dir, "mixed");
        let json = std::fs::read_to_string(&path).unwrap();
        assert!(json.contains("\"version\": 2"));
        assert!(json.contains("\"horizontal\""));
        assert!(json.contains("\"vertical\""));
        assert!(!json.contains("\"split\":"));

        let loaded = load_in(&dir).unwrap();
        assert_eq!(loaded.version, SESSION_VERSION);
        assert_eq!(loaded.workspaces["mixed"], workspace);
        assert_eq!(loaded.workspaces["mixed"].tabs[0].layout, layout);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn legacy_single_axis_sessions_migrate_to_split_tree() {
        let dir = temp_path("legacy-migrate");
        let workspaces = workspaces_dir_in(&dir);
        std::fs::create_dir_all(&workspaces).unwrap();
        let legacy = serde_json::json!({
            "version": 1,
            "name": "legacy",
            "clean_exit": true,
            "workspace": {
                "active_tab": 0,
                "tabs": [{
                    "cwd": "/tmp",
                    "title": "legacy",
                    "split": "horizontal",
                    "active_pane": 2,
                    "panes": [
                        {"title": "one"},
                        {"title": "two"},
                        {"title": "three"}
                    ]
                }]
            }
        });
        std::fs::write(
            workspace_file_in(&dir, "legacy"),
            serde_json::to_string_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let loaded = load_in(&dir).unwrap();
        let workspace = &loaded.workspaces["legacy"];
        let tab = &workspace.tabs[0];
        assert_eq!(tab.panes.len(), 3);
        assert_eq!(tab.active_pane, 2);
        assert_eq!(tab.layout, PaneTree::even_split(SplitAxis::Horizontal, 3));
        assert!(tab.layout.sanitized(tab.panes.len()).is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn versioned_v1_fixture_migrates_workspace_pane_bookmark_and_clean_exit() {
        let dir = temp_path("v1-fixture");
        let path = write_fixture(
            &dir,
            "v1.json",
            include_str!("../tests/fixtures/sessions/v1.json"),
        );
        let original = std::fs::read(&path).unwrap();

        let report = load_report_in(&dir);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let loaded = report.state.expect("v1 workspace should migrate");
        assert_eq!(loaded.version, SESSION_VERSION);
        assert_eq!(loaded.clean.get("migrated"), Some(&true));

        let workspace = &loaded.workspaces["migrated"];
        assert_eq!(workspace.active_tab, 0);
        let tab = &workspace.tabs[0];
        assert_eq!(tab.cwd.as_deref(), Some("/tmp/workspace-root"));
        assert_eq!(tab.title.as_deref(), Some("backend"));
        assert_eq!(tab.active_pane, 1);
        assert_eq!(tab.panes.len(), 2);
        assert_eq!(tab.layout, PaneTree::even_split(SplitAxis::Vertical, 2));
        assert!(tab.layout.sanitized(tab.panes.len()).is_some());

        assert_eq!(tab.panes[0].cwd.as_deref(), Some("/tmp/pane-a"));
        assert_eq!(tab.panes[0].title.as_deref(), Some("editor"));
        assert_eq!(tab.panes[0].bookmarks.len(), 1);
        let bookmark = &tab.panes[0].bookmarks[0];
        assert_eq!(bookmark.id, 7);
        assert_eq!(bookmark.command, "cargo test");
        assert_eq!(bookmark.cwd.as_deref(), Some("/tmp/pane-a"));
        assert_eq!(bookmark.exit_code, Some(0));
        assert_eq!(bookmark.ended_ms, Some(250));
        assert!(bookmark.bookmarked);
        assert_eq!(bookmark.output, "test result: ok");

        assert_eq!(tab.panes[1].cwd.as_deref(), Some("/tmp/pane-b"));
        assert_eq!(tab.panes[1].title.as_deref(), Some("runner"));
        let remote = tab.panes[1].remote.as_ref().expect("remote metadata");
        assert_eq!(remote.alias, "devbox");
        assert_eq!(remote.host_name, "devbox.example");
        assert_eq!(remote.user.as_deref(), Some("dev"));
        assert_eq!(remote.port, Some(2222));
        assert!(remote.marker_channel);
        assert!(!remote.connected);

        // Migration is read-only and deterministic: loading again yields the
        // same workspace, and no recovery copy is made for a supported file.
        let again = load_report_in(&dir).state.unwrap();
        assert_eq!(again.workspaces["migrated"], *workspace);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(!path.with_file_name("v1.json.bak").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn versioned_v2_fixture_loads_as_current_schema() {
        let dir = temp_path("v2-fixture");
        let path = write_fixture(
            &dir,
            "v2.json",
            include_str!("../tests/fixtures/sessions/v2.json"),
        );

        let report = load_report_in(&dir);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let loaded = report.state.expect("v2 workspace should load");
        assert_eq!(loaded.version, SESSION_VERSION);
        assert_eq!(loaded.clean.get("current"), Some(&false));
        let workspace = &loaded.workspaces["current"];
        assert_eq!(workspace.active_tab, 1);
        assert_eq!(workspace.tabs.len(), 2);
        assert_eq!(workspace.tabs[0].title.as_deref(), Some("shell"));
        let mixed = &workspace.tabs[1];
        assert_eq!(mixed.active_pane, 1);
        assert_eq!(mixed.panes.len(), 3);
        assert_eq!(mixed.panes[1].bookmarks.len(), 1);
        assert_eq!(mixed.panes[1].bookmarks[0].command, "cargo build");
        assert_eq!(
            mixed.layout,
            PaneTree::split(
                SplitAxis::Vertical,
                0.6,
                PaneTree::pane(0),
                PaneTree::split(
                    SplitAxis::Horizontal,
                    0.4,
                    PaneTree::pane(1),
                    PaneTree::pane(2),
                ),
            )
        );
        assert!(!path.with_file_name("v2.json.bak").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn live_session_metadata_roundtrips_and_old_snapshots_default_none() {
        let dir = temp_path("live-session");
        write_fixture(
            &dir,
            "v2.json",
            include_str!("../tests/fixtures/sessions/v2.json"),
        );
        let old = load_in(&dir).unwrap();
        assert!(old.workspaces["current"]
            .tabs
            .iter()
            .flat_map(|tab| tab.panes.iter())
            .all(|pane| pane.live_session.is_none()));

        let live = crate::live_session::LiveSession {
            hook_dir: Some("repterm-1234-00000000000000ab".to_owned()),
            ..crate::live_session::LiveSession::new("repterm-1000-0000000000000001")
        };
        let workspace = Workspace {
            tabs: vec![TabSnapshot {
                panes: vec![PaneSnapshot {
                    live_session: Some(live.clone()),
                    ..PaneSnapshot::default()
                }],
                ..TabSnapshot::default()
            }],
            active_tab: 0,
        };
        save_workspace_in(&dir, "live", &workspace, true).unwrap();
        let loaded = load_in(&dir).unwrap();
        assert_eq!(
            loaded.workspaces["live"].tabs[0].panes[0].live_session,
            Some(live)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn newer_version_fixture_is_reported_preserved_and_not_overwritten() {
        let dir = temp_path("v3-fixture");
        let original = include_str!("../tests/fixtures/sessions/v3.json");
        let path = write_workspace_fixture(&dir, "future", original);

        let report = load_report_in(&dir);
        assert_eq!(report.state, None);
        assert_eq!(report.warnings.len(), 1);
        let warning = &report.warnings[0];
        assert_eq!(warning.path, path);
        assert!(
            warning
                .message
                .contains("unsupported newer session version 3"),
            "{}",
            warning.message
        );
        assert!(
            warning.message.contains("supports up to version 2"),
            "{}",
            warning.message
        );
        assert!(
            warning.message.contains("recovery copy kept at"),
            "{}",
            warning.message
        );

        let backup = path.with_file_name(format!(
            "{}.bak",
            path.file_name().unwrap().to_string_lossy()
        ));
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
        assert_eq!(std::fs::read(&backup).unwrap(), original.as_bytes());

        let error = save_workspace_in(&dir, "future", &Workspace::default(), true).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(error.to_string().contains("refusing to overwrite"));
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
        assert_eq!(std::fs::read(&backup).unwrap(), original.as_bytes());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn corrupt_fixture_is_reported_recoverable_and_not_overwritten() {
        let dir = temp_path("corrupt-fixture");
        let original = include_str!("../tests/fixtures/sessions/corrupt.json");
        let path = write_workspace_fixture(&dir, "broken", original);

        let report = load_report_in(&dir);
        assert_eq!(report.state, None);
        assert_eq!(report.warnings.len(), 1);
        let warning = &report.warnings[0];
        assert_eq!(warning.path, path);
        assert!(
            warning.message.contains("invalid session JSON"),
            "{}",
            warning.message
        );
        assert!(
            warning.message.contains("recovery copy kept at"),
            "{}",
            warning.message
        );

        let backup = path.with_file_name(format!(
            "{}.bak",
            path.file_name().unwrap().to_string_lossy()
        ));
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
        assert_eq!(std::fs::read(&backup).unwrap(), original.as_bytes());

        let error = save_workspace_in(&dir, "broken", &Workspace::default(), true).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
        assert_eq!(std::fs::read(&backup).unwrap(), original.as_bytes());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn invalid_file_warning_does_not_hide_valid_workspaces() {
        let dir = temp_path("mixed-valid");
        write_fixture(
            &dir,
            "v2.json",
            include_str!("../tests/fixtures/sessions/v2.json"),
        );
        write_workspace_fixture(
            &dir,
            "future",
            include_str!("../tests/fixtures/sessions/v3.json"),
        );

        let report = load_report_in(&dir);
        let loaded = report.state.expect("valid workspace should still load");
        assert!(loaded.workspaces.contains_key("current"));
        assert!(!loaded.workspaces.contains_key("future"));
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].message.contains("version 3"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preserved_recovery_copies_do_not_overwrite_earlier_backups() {
        let dir = temp_path("backup-suffix");
        let path = write_fixture(&dir, "future.json", "{ first corrupt");
        let first = preserve_recovery_copy(&path).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"{ first corrupt");

        std::fs::write(&path, "{ second corrupt").unwrap();
        let second = preserve_recovery_copy(&path).unwrap();
        assert_ne!(second, first);
        assert_eq!(second.file_name().unwrap(), "future.json.bak.1");
        assert_eq!(
            std::fs::read(&first).unwrap(),
            b"{ first corrupt",
            "older recovery data must not be overwritten"
        );
        assert_eq!(std::fs::read(&second).unwrap(), b"{ second corrupt");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn workspaces_are_stored_in_separate_files() {
        let dir = temp_path("split");
        let backend = Workspace {
            tabs: vec![TabSnapshot::default()],
            active_tab: 0,
        };
        let frontend = Workspace::default();
        save_workspace_in(&dir, "backend", &backend, false).unwrap();
        save_workspace_in(&dir, "frontend", &frontend, true).unwrap();
        set_active_workspace_in(&dir, "frontend").unwrap();

        let loaded = load_in(&dir).unwrap();
        assert_eq!(loaded.active_workspace, "frontend");
        assert_eq!(loaded.workspaces["backend"], backend);
        assert_eq!(loaded.workspaces["frontend"], frontend);
        assert_eq!(loaded.clean.get("backend"), Some(&false));
        assert_eq!(loaded.clean.get("frontend"), Some(&true));
        assert!(needs_recovery(&loaded, "backend"));
        assert!(!needs_recovery(&loaded, "frontend"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn malformed_workspace_is_treated_as_missing() {
        let dir = temp_path("malformed");
        let workspaces = workspaces_dir_in(&dir);
        std::fs::create_dir_all(&workspaces).unwrap();
        std::fs::write(workspaces.join("broken.json"), "{not json").unwrap();
        assert_eq!(load_in(&dir), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bookmarks_roundtrip_without_output() {
        let dir = temp_path("bookmarks");
        let bookmark = |command: &str, output: &str| crate::blocks::CommandBlock {
            id: 1,
            command: command.to_owned(),
            output: output.to_owned(),
            output_lines: output.lines().count(),
            displayed_lines: 0,
            bookmarked: true,
            ended_ms: Some(2),
            ..crate::blocks::CommandBlock::default()
        };
        let workspace = Workspace {
            tabs: vec![TabSnapshot {
                panes: vec![PaneSnapshot {
                    bookmarks: vec![
                        bookmark("cargo test", "tests failed"),
                        bookmark("env", "GITHUB_TOKEN=secret"),
                    ],
                    ..PaneSnapshot::default()
                }],
                ..TabSnapshot::default()
            }],
            active_tab: 0,
        };
        save_workspace_in(&dir, "default", &workspace, true).unwrap();
        let path = workspace_file_in(&dir, "default");
        let json = std::fs::read_to_string(&path).unwrap();
        assert!(json.contains("cargo test"));
        assert!(!json.contains("tests failed"));
        assert!(!json.contains("GITHUB_TOKEN"));
        assert!(!json.contains("secret"));

        let loaded = load_in(&dir).unwrap();
        let bookmarks = &loaded.workspaces["default"].tabs[0].panes[0].bookmarks;
        assert_eq!(bookmarks.len(), 2);
        assert!(bookmarks.iter().all(|bookmark| bookmark.output.is_empty()));
        assert!(bookmarks.iter().all(|bookmark| bookmark.output_lines == 0));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn secrets_are_never_written_to_disk() {
        let dir = temp_path("secrets");
        let workspace = Workspace {
            tabs: vec![TabSnapshot {
                cwd: Some("/tmp/ghp_cwd".to_owned()),
                title: Some("AWS_SECRET=xxx".to_owned()),
                panes: vec![PaneSnapshot {
                    cwd: Some("/tmp/ghp_abc".to_owned()),
                    title: Some("GITHUB_TOKEN=abc".to_owned()),
                    ..PaneSnapshot::default()
                }],
                ..TabSnapshot::default()
            }],
            active_tab: 0,
        };
        save_workspace_in(&dir, "default", &workspace, true).unwrap();
        let path = workspace_file_in(&dir, "default");
        let json = std::fs::read_to_string(&path).unwrap();

        assert!(!json.contains("AWS_SECRET"));
        assert!(!json.contains("GITHUB_TOKEN"));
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
            "curl -u user:pass https://example.com",
            "psql postgres://user:pass@host/db",
            "git clone https://user:token@github.com/org/repo.git",
            "mysql -pS3cr3t -h db",
            "curl --user=user:pass https://example.com",
        ] {
            assert!(contains_secret(line), "{line} should be filtered");
        }
        for line in ["cargo test -p crate", "mkdir -p build", "ssh -p 2222 host"] {
            assert!(!contains_secret(line), "{line} should be kept");
        }
        assert!(!contains_secret("cargo build --release"));
        assert!(!contains_secret("git commit -m fix"));
        assert!(!contains_secret("task-runner"));
        assert!(!contains_secret("keyboard"));
        assert!(!contains_secret("tokenizer"));
        assert!(contains_secret("API_KEY=1"));
        assert!(contains_secret("AUTH_TOKEN=abc"));
    }

    #[test]
    fn only_unclean_snapshots_with_tabs_need_recovery() {
        let mut state = SessionState::new();
        assert!(!needs_recovery(&state, DEFAULT_WORKSPACE));
        state.workspaces.insert(
            DEFAULT_WORKSPACE.to_owned(),
            Workspace {
                tabs: vec![TabSnapshot::default()],
                active_tab: 0,
            },
        );
        state.clean.insert(DEFAULT_WORKSPACE.to_owned(), false);
        assert!(needs_recovery(&state, DEFAULT_WORKSPACE));
        state.clean.insert(DEFAULT_WORKSPACE.to_owned(), true);
        assert!(!needs_recovery(&state, DEFAULT_WORKSPACE));
        state.clean.insert("backend".to_owned(), false);
        state.workspaces.insert(
            "backend".to_owned(),
            Workspace {
                tabs: vec![TabSnapshot::default()],
                active_tab: 0,
            },
        );
        assert!(!needs_recovery(&state, DEFAULT_WORKSPACE));
        assert!(needs_recovery(&state, "backend"));
    }

    #[test]
    fn workspace_names_are_encoded_without_collisions() {
        assert_eq!(encode_name("backend"), "backend");
        assert_ne!(encode_name("a/b"), encode_name("a%2Fb"));
        assert_ne!(encode_name("a b"), encode_name("a_b"));
        assert_eq!(encode_name(""), "%00");
        assert_ne!(workspace_key("Backend"), workspace_key("backend"));
    }

    #[test]
    fn clear_removes_workspaces_but_keeps_locks() {
        let dir = temp_path("clear");
        clear_in(&dir).unwrap();
        let lock = lock_workspace_in(&dir, "backend").unwrap();
        assert!(lock.is_some());
        let workspace = Workspace {
            tabs: vec![TabSnapshot::default()],
            active_tab: 0,
        };
        save_workspace_in(&dir, "backend", &workspace, true).unwrap();
        clear_in(&dir).unwrap();
        assert!(!workspace_file_in(&dir, "backend").exists());
        assert!(workspace_lock_in(&dir, "backend").exists());
        assert!(!active_file_in(&dir).exists());
        drop(lock);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn second_instance_cannot_lock_a_live_workspace() {
        let dir = temp_path("lock");
        let held = lock_workspace_in(&dir, "backend").unwrap();
        assert!(held.is_some());
        assert!(lock_workspace_in(&dir, "backend").unwrap().is_none());
        drop(held);
        assert!(lock_workspace_in(&dir, "backend").unwrap().is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_accepts_legacy_snapshots_and_falls_back_from_a_stale_active_marker() {
        let dir = temp_path("legacy-load");
        let workspaces = workspaces_dir_in(&dir);
        std::fs::create_dir_all(&workspaces).unwrap();
        // Older workspace files predate fields such as `version`, `split`,
        // `active_pane`, and bookmark metadata. Missing fields must default
        // instead of discarding the user's saved layout.
        std::fs::write(
            workspaces.join("legacy.json"),
            r#"{
                "name": " legacy ",
                "clean_exit": false,
                "workspace": {
                    "tabs": [{"title": "old tab", "panes": [{}]}],
                    "active_tab": 0
                }
            }"#,
        )
        .unwrap();
        std::fs::write(workspaces.join("broken.json"), "{not json").unwrap();
        std::fs::write(
            workspaces.join("empty.json"),
            r#"{"name":"   ","workspace":{}}"#,
        )
        .unwrap();
        std::fs::write(workspaces.join("notes.txt"), "ignore me").unwrap();
        std::fs::write(active_file_in(&dir), "missing-workspace").unwrap();

        let loaded = load_in(&dir).unwrap();
        assert_eq!(loaded.active_workspace, "legacy");
        assert_eq!(loaded.clean.get("legacy"), Some(&false));
        let workspace = &loaded.workspaces["legacy"];
        assert_eq!(workspace.tabs.len(), 1);
        assert_eq!(workspace.tabs[0].title.as_deref(), Some("old tab"));
        assert_eq!(workspace.tabs[0].panes.len(), 1);
        assert!(workspace.tabs[0].panes[0].bookmarks.is_empty());

        std::fs::remove_file(workspaces.join("legacy.json")).unwrap();
        assert_eq!(load_in(&dir), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clear_removes_the_legacy_session_file_and_keeps_unrelated_files() {
        let dir = temp_path("legacy-clear");
        clear_in(&dir).unwrap();
        let workspaces = workspaces_dir_in(&dir);
        std::fs::create_dir_all(&workspaces).unwrap();
        std::fs::write(legacy_session_file_in(&dir), "{}").unwrap();
        std::fs::write(active_file_in(&dir), "default").unwrap();
        std::fs::write(workspaces.join("keep.txt"), "keep").unwrap();
        std::fs::write(workspaces.join("old.json"), "{}").unwrap();

        clear_in(&dir).unwrap();
        assert!(!legacy_session_file_in(&dir).exists());
        assert!(!active_file_in(&dir).exists());
        assert!(!workspaces.join("old.json").exists());
        assert!(workspaces.join("keep.txt").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn workspace_validation_and_secret_bookmark_filtering_cover_edge_cases() {
        assert_eq!(
            valid_workspace_name("  backend  "),
            Some("backend".to_owned())
        );
        assert_eq!(valid_workspace_name(""), None);
        assert_eq!(valid_workspace_name("-leading-dash"), None);
        assert_eq!(valid_workspace_name(&"x".repeat(65)), None);
        assert_eq!(valid_workspace_name("my_API_KEY"), None);

        let dir = temp_path("bookmark-secrets");
        let bookmark =
            |command: &str, cwd: Option<&str>, output: &str| crate::blocks::CommandBlock {
                id: 1,
                command: command.to_owned(),
                cwd: cwd.map(str::to_owned),
                output: output.to_owned(),
                output_lines: output.lines().count(),
                bookmarked: true,
                ended_ms: Some(2),
                ..crate::blocks::CommandBlock::default()
            };
        let workspace = Workspace {
            tabs: vec![TabSnapshot {
                panes: vec![PaneSnapshot {
                    bookmarks: vec![
                        bookmark("cargo test", Some("/repo"), "secret output"),
                        bookmark("echo GITHUB_TOKEN=abc", Some("/repo"), ""),
                        bookmark("pwd", Some("/tmp/ghp_abc"), ""),
                    ],
                    ..PaneSnapshot::default()
                }],
                ..TabSnapshot::default()
            }],
            active_tab: 0,
        };
        save_workspace_in(&dir, "default", &workspace, true).unwrap();
        let loaded = load_in(&dir).unwrap();
        let bookmarks = &loaded.workspaces["default"].tabs[0].panes[0].bookmarks;
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].command, "cargo test");
        assert_eq!(bookmarks[0].cwd.as_deref(), Some("/repo"));
        assert!(bookmarks[0].output.is_empty());
        assert_eq!(bookmarks[0].output_lines, 0);
        std::fs::remove_dir_all(&dir).ok();
    }
}
