use crate::gitinfo::expand_home;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Keep temporary names well below the common 255-byte NAME_MAX limit so
/// writing a file with a near-limit basename still succeeds.
const MAX_TEMP_BASENAME_BYTES: usize = 128;

pub const MAX_READ_BYTES: usize = 65_536;
pub const MAX_WRITE_BYTES: usize = 262_144;
pub const MAX_LIST_ENTRIES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolName {
    ListDir,
    ReadFile,
    WriteFile,
    EditFile,
    Exec,
}

impl ToolName {
    pub fn is_write(self) -> bool {
        matches!(self, Self::WriteFile | Self::EditFile)
    }
}

/// Result of evaluating a filesystem tool call against the path policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolDecision {
    /// Read-only call inside the tab directory.
    Allow,
    /// Needs an explicit human decision (all writes and every outside path).
    Prompt,
    /// Never allowed, even with a previously granted session permission.
    Deny(&'static str),
}

impl ToolName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ListDir => "list_dir",
            Self::ReadFile => "read_file",
            Self::WriteFile => "write_file",
            Self::EditFile => "edit_file",
            Self::Exec => "exec",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(name: &str) -> Option<Self> {
        match name {
            "list_dir" => Some(Self::ListDir),
            "read_file" => Some(Self::ReadFile),
            "write_file" => Some(Self::WriteFile),
            "edit_file" => Some(Self::EditFile),
            "exec" => Some(Self::Exec),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutcome {
    pub call_id: String,
    pub content: String,
    pub changed_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PermissionKey {
    pub tool: ToolName,
    pub path: PathBuf,
}

fn parameters(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
    })
}

pub fn tool_definitions() -> Vec<Value> {
    let reason = json!({"type": "string", "description": "Brief reason for the operation"});
    let path = json!({"type": "string", "description": "Path to the file or directory"});
    let definition = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": parameters(properties, required),
            },
        })
    };
    vec![
        definition(
            "list_dir",
            "List one level of a directory inside the project",
            json!({"path": path, "reason": reason}),
            &["path", "reason"],
        ),
        definition(
            "read_file",
            "Read a text file inside the project",
            json!({"path": path, "reason": reason}),
            &["path", "reason"],
        ),
        definition(
            "write_file",
            "Create or overwrite a text file inside the project",
            json!({"path": path, "content": {"type": "string"}, "reason": reason}),
            &["path", "content", "reason"],
        ),
        definition(
            "edit_file",
            "Replace a single occurrence of text in a file",
            json!({
                "path": path,
                "old": {"type": "string"},
                "new": {"type": "string"},
                "reason": reason,
            }),
            &["path", "old", "new", "reason"],
        ),
    ]
}

/// The `exec` tool is only offered when agent execute mode is enabled.
pub fn exec_tool_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "exec",
            "description": "Propose one shell command to run in the active terminal; the user approves it per command",
            "parameters": parameters(
                json!({
                    "cmd": {"type": "string", "description": "Single shell command to run"},
                    "reason": {"type": "string", "description": "Brief reason for the command"},
                }),
                &["cmd", "reason"],
            ),
        },
    })
}

fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() {
                    result.push("..");
                }
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

pub fn resolve_path(raw: &str, cwd: &Path, home: Option<&str>) -> Result<PathBuf, String> {
    let path = match expand_home(raw, home) {
        Some(expanded) => PathBuf::from(expanded),
        None => cwd.join(raw),
    };
    let path = normalize(&path);
    let mut missing = Vec::new();
    let mut ancestor = path.as_path();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(ancestor) {
            let mut resolved = canonical;
            for name in missing.iter().rev() {
                resolved.push(name);
            }
            return Ok(resolved);
        }
        match ancestor.file_name() {
            Some(name) => {
                missing.push(name.to_os_string());
                ancestor = ancestor.parent().unwrap_or(Path::new("/"));
            }
            None => return Err("Could not resolve path".into()),
        }
    }
}

pub fn is_within(path: &Path, cwd: &Path) -> bool {
    path.starts_with(cwd)
}

/// True when any component below `cwd` is a symlink. A dangling link cannot be
/// canonicalized, so it would otherwise look like a harmless in-tab path while
/// the actual write follows the link outside the tab.
fn has_symlink_component(path: &Path, cwd: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(cwd) else {
        return false;
    };
    let mut current = cwd.to_path_buf();
    for component in relative.components() {
        current.push(component);
        if std::fs::symlink_metadata(&current)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return true;
        }
    }
    false
}

fn component_eq(path: &Path, name: &str) -> bool {
    path.components()
        .any(|component| component.as_os_str().eq_ignore_ascii_case(name))
}

/// Paths that must never be touched by the agent, even inside the tab
/// directory. Credentials and private keys are the final red line.
pub fn sensitive_path_reason(path: &Path) -> Option<&'static str> {
    for component in path.components() {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        let name = name.to_string_lossy().to_ascii_lowercase();
        if name == ".ssh" {
            return Some("SSH directory is always denied");
        }
        if name == ".aws" {
            return Some("AWS credentials are always denied");
        }
        if matches!(
            name.as_str(),
            ".netrc" | ".git-credentials" | ".npmrc" | ".pypirc" | ".kube"
        ) {
            return Some("credential files are always denied");
        }
        if name.starts_with(".env") {
            return Some("environment files are always denied");
        }
        if name.starts_with("id_rsa") || name.starts_with("id_ed25519") {
            return Some("private keys are always denied");
        }
    }
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pem") || ext.eq_ignore_ascii_case("key"))
    {
        return Some("certificate and key files are always denied");
    }
    None
}

/// Writes inside `.git` must be approved on every call: a session grant must
/// not silently rewrite hooks, config, or object files.
pub fn requires_fresh_approval(path: &Path) -> bool {
    component_eq(path, ".git")
}

/// A regular file with more than one hard link can alias a denied path (for
/// example `~/.ssh/id_rsa`) under a harmless name inside the tab directory.
/// The name-based denylist cannot see the alias, so reject multi-linked files.
#[cfg(unix)]
fn hardlinked_reason(path: &Path) -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file() && metadata.nlink() > 1)
        .map(|_| "hard-linked files can alias protected paths and are always denied")
}

#[cfg(not(unix))]
fn hardlinked_reason(_path: &Path) -> Option<&'static str> {
    None
}

/// Applies the filesystem policy. Writes always prompt so the UI can show a
/// diff; reads inside the tab directory run automatically; sensitive paths are
/// denied before any permission can be granted.
pub fn classify_tool(
    call: &ToolCall,
    cwd: &Path,
    home: Option<&str>,
) -> Result<ToolDecision, String> {
    let name =
        ToolName::from_str(&call.name).ok_or_else(|| format!("Unknown tool: {}", call.name))?;
    if name == ToolName::Exec {
        return Err("exec commands run through the active terminal".into());
    }
    let args: Value = serde_json::from_str(&call.arguments)
        .map_err(|e| format!("Invalid JSON arguments: {e}"))?;
    let raw = string_field(&args, "path")?;
    // Check the lexical path as well as the resolved one: a symlink such as
    // `~/.ssh -> ~/dotfiles/ssh` would otherwise lose the sensitive name after
    // canonicalization and fall back to an approval prompt.
    if let Some(reason) = sensitive_path_reason(Path::new(&raw)) {
        return Ok(ToolDecision::Deny(reason));
    }
    let path = resolve_path(&raw, cwd, home)?;
    if let Some(reason) = sensitive_path_reason(&path) {
        return Ok(ToolDecision::Deny(reason));
    }
    if let Some(reason) = hardlinked_reason(&path) {
        return Ok(ToolDecision::Deny(reason));
    }
    if name.is_write() {
        // A dangling symlink stays unresolved, so the path still looks like it
        // is inside the tab even though the write would follow it elsewhere.
        if has_symlink_component(&path, cwd) {
            return Ok(ToolDecision::Deny(
                "writes through symlinks are always denied",
            ));
        }
        return Ok(ToolDecision::Prompt);
    }
    if requires_fresh_approval(&path) || requires_fresh_approval(Path::new(&raw)) {
        return Ok(ToolDecision::Prompt);
    }
    if is_within(&path, cwd) {
        Ok(ToolDecision::Allow)
    } else {
        Ok(ToolDecision::Prompt)
    }
}

/// Builds a compact before/after preview for the approval card. It is data for
/// the human reviewer and is never written to the audit log.
pub fn change_preview(call: &ToolCall, cwd: &Path, home: Option<&str>) -> Result<String, String> {
    let name =
        ToolName::from_str(&call.name).ok_or_else(|| format!("Unknown tool: {}", call.name))?;
    let args: Value = serde_json::from_str(&call.arguments)
        .map_err(|e| format!("Invalid JSON arguments: {e}"))?;
    let raw = string_field(&args, "path")?;
    let path = resolve_path(&raw, cwd, home)?;
    let (before, after) = match name {
        ToolName::WriteFile => {
            let content = string_field(&args, "content")?;
            let before = read_preview_text(&path)?;
            (before, content)
        }
        ToolName::EditFile => {
            let old = string_field(&args, "old")?;
            let new = string_field(&args, "new")?;
            let before = read_preview_text(&path)?;
            let after = before.replacen(&old, &new, 1);
            (before, after)
        }
        _ => return Err("Diff preview is only available for write_file and edit_file".into()),
    };
    Ok(preview_text(&relative_path(&path, cwd), &before, &after))
}

/// Reads an existing file for the approval preview without following FIFOs,
/// devices, or files large enough to stall or exhaust the UI thread. The real
/// `write_file`/`edit_file` paths keep their own size checks.
fn read_preview_text(path: &Path) -> Result<String, String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_WRITE_BYTES as u64 => {
            match read_bounded_text(path, MAX_WRITE_BYTES) {
                Ok(read) if !read.truncated => Ok(read.text),
                Ok(_) => Err("Diff preview is unavailable for this file".into()),
                Err(err) if err.contains("non-regular") => {
                    Err("Diff preview is unavailable for this file".into())
                }
                Err(err) => Err(err),
            }
        }
        Ok(_) => Err("Diff preview is unavailable for this file".into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(format!("Could not read: {err}")),
    }
}

fn preview_text(label: &str, before: &str, after: &str) -> String {
    const MAX_PREVIEW_LINES: usize = 160;
    let old: Vec<&str> = before.lines().collect();
    let new: Vec<&str> = after.lines().collect();
    let mut start = 0;
    while start < old.len() && start < new.len() && old[start] == new[start] {
        start += 1;
    }
    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > start && new_end > start && old[old_end - 1] == new[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let mut out = format!("--- a/{label}\n+++ b/{label}\n");
    if old_end == start && new_end == start {
        out.push_str("(no changes)\n");
        return out;
    }
    let mut lines = 0;
    for line in &old[start..old_end] {
        if lines >= MAX_PREVIEW_LINES {
            out.push_str("... (preview truncated)\n");
            return out;
        }
        out.push('-');
        out.push_str(line);
        out.push('\n');
        lines += 1;
    }
    for line in &new[start..new_end] {
        if lines >= MAX_PREVIEW_LINES {
            out.push_str("... (preview truncated)\n");
            return out;
        }
        out.push('+');
        out.push_str(line);
        out.push('\n');
        lines += 1;
    }
    out
}

fn relative_path(path: &Path, cwd: &Path) -> String {
    path.strip_prefix(cwd)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

fn string_field(args: &Value, name: &str) -> Result<String, String> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing argument '{name}'"))
}

struct BoundedText {
    text: String,
    truncated: bool,
    total_len: u64,
}

/// Opens a readable regular file without blocking on FIFOs or special files,
/// and re-checks the type on the opened descriptor so a swap after metadata
/// lookup still fails promptly instead of hanging the worker.
fn open_regular_read(path: &Path) -> Result<(File, u64), String> {
    let metadata = std::fs::metadata(path).map_err(|e| format!("Could not read: {e}"))?;
    if !metadata.is_file() {
        return Err("Refusing to read a non-regular file".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("Could not read: {e}"))?;
    let metadata = file
        .metadata()
        .map_err(|e| format!("Could not read: {e}"))?;
    if !metadata.is_file() {
        return Err("Refusing to read a non-regular file".into());
    }
    Ok((file, metadata.len()))
}

/// Reads at most `limit + 1` bytes from a regular UTF-8 file. `truncated` is
/// true when an additional byte existed, so callers never load an arbitrarily
/// large file just to discard the tail.
fn read_bounded_text(path: &Path, limit: usize) -> Result<BoundedText, String> {
    let (file, file_len) = open_regular_read(path)?;
    let capacity = file_len.min(limit as u64 + 1) as usize;
    let mut bytes = Vec::with_capacity(capacity);
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read: {e}"))?;
    if bytes.len() <= limit {
        let text = String::from_utf8(bytes).map_err(|e| format!("File is not valid UTF-8: {e}"))?;
        return Ok(BoundedText {
            text,
            truncated: false,
            total_len: file_len,
        });
    }
    let total_len = file_len.max(bytes.len() as u64);
    let valid_end = match std::str::from_utf8(&bytes) {
        Ok(text) => text.len(),
        // A multibyte character cut by the limit is fine: the file is truncated
        // at the last complete character before the limit below.
        Err(err) if err.error_len().is_none() => err.valid_up_to(),
        Err(err) => return Err(format!("File is not valid UTF-8: {err}")),
    };
    let valid = std::str::from_utf8(&bytes[..valid_end])
        .map_err(|e| format!("File is not valid UTF-8: {e}"))?;
    let mut end = valid.len().min(limit);
    while !valid.is_char_boundary(end) {
        end -= 1;
    }
    Ok(BoundedText {
        text: valid[..end].to_owned(),
        truncated: true,
        total_len,
    })
}

fn read_text_limited(path: &Path, limit: usize) -> Result<String, String> {
    let read = read_bounded_text(path, limit)?;
    if read.truncated {
        return Err(format!("File exceeds the limit of {limit} bytes"));
    }
    Ok(read.text)
}

fn read_file(path: &Path) -> Result<String, String> {
    let read = read_bounded_text(path, MAX_READ_BYTES)?;
    if !read.truncated {
        return Ok(read.text);
    }
    Ok(format!(
        "{}\n[truncated to {} bytes of {}]",
        read.text, MAX_READ_BYTES, read.total_len
    ))
}

/// Removes the temporary file unless the write committed by renaming it into
/// place. Kept separate from the handle so it also runs on early errors.
struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn temp_file_stem(file_name: &std::ffi::OsStr) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let bytes = file_name.as_bytes();
        OsString::from_vec(bytes[..bytes.len().min(MAX_TEMP_BASENAME_BYTES)].to_vec())
    }
    #[cfg(not(unix))]
    {
        let text = file_name.to_string_lossy();
        let mut end = text.len().min(MAX_TEMP_BASENAME_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        OsString::from(&text[..end])
    }
}

fn unique_temp_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("file"));
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut name = OsString::from(".");
    name.push(temp_file_stem(file_name));
    name.push(format!(".tmp.{}.{}", std::process::id(), sequence));
    parent.join(name)
}

fn create_temp_file(
    path: &Path,
    existing: Option<&Permissions>,
) -> std::io::Result<(PathBuf, File)> {
    #[cfg(not(unix))]
    let _ = existing;
    for _ in 0..32 {
        let tmp = unique_temp_path(path);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(permissions) = existing {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            // Match the existing file from creation so a restrictive mode is
            // never briefly relaxed while the temporary file is written.
            options.mode(permissions.mode() & 0o7777);
        }
        match options.open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique temporary file",
    ))
}

/// Writes `content` to a temporary file in the target directory, syncs it,
/// preserves the target's permissions when it already exists, and renames it
/// over the target. Any failure removes the temporary file and leaves the
/// original untouched.
///
/// On Unix `rename(2)` replaces the directory entry atomically. On Windows
/// `std::fs::rename` uses `MoveFileExW` with replace semantics, so the same
/// guarantee holds as long as no other process holds the target open.
fn atomic_write_with<W, R>(path: &Path, content: &str, write: W, rename: R) -> std::io::Result<()>
where
    W: FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
    R: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    let existing = std::fs::metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file());
    if existing.is_some() {
        // Respect the target's write permission/ACL before replacing it.
        OpenOptions::new().write(true).open(path)?;
    }
    let existing = existing.map(|metadata| metadata.permissions());
    let (tmp, mut file) = create_temp_file(path, existing.as_ref())?;
    let mut guard = TempFileGuard {
        path: tmp.clone(),
        armed: true,
    };
    write(&mut file, content.as_bytes())?;
    if let Some(permissions) = existing {
        file.set_permissions(permissions)?;
    }
    file.sync_all()?;
    // Close the handle before rename so Windows does not reject replacement
    // or deletion while the temporary file is still open.
    drop(file);
    rename(&guard.path, path)?;
    guard.armed = false;
    Ok(())
}

fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    atomic_write_with(
        path,
        content,
        |file, bytes| file.write_all(bytes),
        |from, to| std::fs::rename(from, to),
    )
}

fn write_file(path: &Path, content: &str) -> Result<(), String> {
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "Content exceeds the limit of {} bytes",
            MAX_WRITE_BYTES
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create directory: {e}"))?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err("Refusing to write to a non-regular file".into());
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("Could not write: {err}")),
    }
    atomic_write(path, content).map_err(|e| format!("Could not write: {e}"))
}

fn edit_file(path: &Path, old: &str, new: &str) -> Result<(), String> {
    let text = read_text_limited(path, MAX_WRITE_BYTES)?;
    let updated = text.replacen(old, new, 1);
    if updated.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "Result exceeds the limit of {} bytes",
            MAX_WRITE_BYTES
        ));
    }
    if text.matches(old).count() != 1 {
        return Err("The text to replace must appear exactly once".into());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|e| format!("Could not write: {e}"))?;
    if !metadata.file_type().is_file() {
        return Err("Refusing to write to a non-regular file".into());
    }
    atomic_write(path, &updated).map_err(|e| format!("Could not write: {e}"))
}

fn list_dir(path: &Path) -> Result<String, String> {
    let metadata = std::fs::metadata(path).map_err(|e| format!("Could not list: {e}"))?;
    if !metadata.is_dir() {
        return Err("Refusing to list a non-directory".into());
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path).map_err(|e| format!("Could not list: {e}"))? {
        let entry = entry.map_err(|e| format!("Could not list: {e}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let metadata = entry
            .metadata()
            .map_err(|e| format!("Could not list: {e}"))?;
        if metadata.is_dir() {
            entries.push(format!("{name}/"));
        } else {
            entries.push(format!("{name} ({})", metadata.len()));
        }
    }
    entries.sort();
    let total = entries.len();
    entries.truncate(MAX_LIST_ENTRIES);
    let mut content = entries.join("\n");
    if total > MAX_LIST_ENTRIES {
        content.push_str(&format!(
            "\n[truncated to {MAX_LIST_ENTRIES} of {total} entries]"
        ));
    }
    Ok(content)
}

/// Result sent back from the bounded filesystem worker.
#[derive(Debug)]
pub enum ToolReply {
    Executed(Result<ToolOutcome, String>),
    Previewed(Result<String, String>),
}

enum ToolRequest {
    Execute {
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
    },
    Preview {
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
    },
}

struct ToolJob {
    request: ToolRequest,
    reply: mpsc::Sender<ToolReply>,
    cancel: Arc<AtomicBool>,
}

/// A single background worker for filesystem tool execution and write-preview
/// generation. The queue and single worker keep slow disks or network mounts
/// off the egui thread without spawning one thread per call. Cancellation is
/// checked before dispatch, so it skips queued jobs but does not interrupt an
/// operation that is already running.
pub struct ToolWorker {
    tx: Sender<ToolJob>,
}

impl Default for ToolWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolWorker {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<ToolJob>();
        std::thread::Builder::new()
            .name("repterm-fs-tools".to_owned())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    if job.cancel.load(Ordering::Relaxed) {
                        continue;
                    }
                    let reply = match job.request {
                        ToolRequest::Execute { call, cwd, home } => {
                            ToolReply::Executed(execute(&call, &cwd, home.as_deref()))
                        }
                        ToolRequest::Preview { call, cwd, home } => {
                            ToolReply::Previewed(change_preview(&call, &cwd, home.as_deref()))
                        }
                    };
                    let _ = job.reply.send(reply);
                }
            })
            .expect("spawn filesystem tool worker");
        Self { tx }
    }

    pub fn execute(
        &self,
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
    ) -> (Receiver<ToolReply>, Arc<AtomicBool>) {
        self.send(ToolRequest::Execute { call, cwd, home })
    }

    pub fn preview(
        &self,
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
    ) -> (Receiver<ToolReply>, Arc<AtomicBool>) {
        self.send(ToolRequest::Preview { call, cwd, home })
    }

    fn send(&self, request: ToolRequest) -> (Receiver<ToolReply>, Arc<AtomicBool>) {
        let (reply, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        match self.tx.send(ToolJob {
            request,
            reply,
            cancel: cancel.clone(),
        }) {
            Ok(()) => {}
            Err(err) => {
                let job = err.0;
                let reply = match job.request {
                    ToolRequest::Execute { .. } => {
                        ToolReply::Executed(Err("Filesystem worker is unavailable".to_owned()))
                    }
                    ToolRequest::Preview { .. } => {
                        ToolReply::Previewed(Err("Filesystem worker is unavailable".to_owned()))
                    }
                };
                let _ = job.reply.send(reply);
            }
        }
        (rx, cancel)
    }
}

pub fn execute(call: &ToolCall, cwd: &Path, home: Option<&str>) -> Result<ToolOutcome, String> {
    let args: Value = serde_json::from_str(&call.arguments)
        .map_err(|e| format!("Invalid JSON arguments: {e}"))?;
    string_field(&args, "reason")?;
    let name =
        ToolName::from_str(&call.name).ok_or_else(|| format!("Unknown tool: {}", call.name))?;
    if name == ToolName::Exec {
        // Exec is intentionally handled by the app turn loop so it runs in the
        // visible tab PTY after the per-command approval gate.
        return Err("exec commands run through the active terminal".into());
    }
    let raw = string_field(&args, "path")?;
    let path = resolve_path(&raw, cwd, home)?;
    let (content, changed_path) = match call.name.as_str() {
        "list_dir" => (list_dir(&path)?, None),
        "read_file" => (read_file(&path)?, None),
        "write_file" => {
            let content = string_field(&args, "content")?;
            write_file(&path, &content)?;
            (
                format!("File written: {raw}"),
                Some(relative_path(&path, cwd)),
            )
        }
        "edit_file" => {
            let old = string_field(&args, "old")?;
            let new = string_field(&args, "new")?;
            edit_file(&path, &old, &new)?;
            (
                format!("File modified: {raw}"),
                Some(relative_path(&path, cwd)),
            )
        }
        _ => return Err(format!("Unknown tool: {}", call.name)),
    };
    Ok(ToolOutcome {
        call_id: call.id.clone(),
        content,
        changed_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn canonicalized_symlink_outside_cwd_is_not_within() {
        let root = std::env::temp_dir().join(format!("repterm-tools-{}", std::process::id()));
        let inside = root.join("repo");
        let outside = root.join("outside");
        std::fs::create_dir_all(inside.join("link_target").parent().unwrap()).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let _ = std::fs::remove_dir_all(&inside);
        std::fs::create_dir_all(&inside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, inside.join("escape")).unwrap();
        let target = resolve_path("escape/file.txt", &inside, None).unwrap();
        assert!(!is_within(&target, &inside));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn dotdot_and_absolute_paths_resolve_outside_cwd() {
        let root = std::env::temp_dir().join(format!("repterm-dot-{}", std::process::id()));
        let cwd = root.join("repo");
        std::fs::create_dir_all(cwd.join("sub")).unwrap();
        let parent = resolve_path("../../etc/passwd", &cwd.join("sub"), None).unwrap();
        assert!(!is_within(&parent, &cwd));
        assert!(!is_within(Path::new("/etc/passwd"), &cwd));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn is_within_compares_path_components_not_string_prefixes() {
        let cwd = Path::new("/repo/project");
        assert!(is_within(Path::new("/repo/project/src/main.rs"), cwd));
        assert!(is_within(cwd, cwd));
        assert!(!is_within(Path::new("/repo/project-other/file"), cwd));
        assert!(!is_within(Path::new("/repo"), cwd));
    }

    #[test]
    fn edit_file_requires_unique_match_and_valid_utf8() {
        let root = std::env::temp_dir().join(format!("repterm-edit-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("f.txt");
        std::fs::write(&path, "one\none\n").unwrap();
        let call = ToolCall {
            id: "c1".into(),
            name: "edit_file".into(),
            arguments: r#"{"path":"f.txt","old":"one","new":"two","reason":"edit"}"#.into(),
        };
        assert!(execute(&call, &root, None).is_err());
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(execute(&call, &root, None).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn write_file_rejects_content_over_limit() {
        let root = std::env::temp_dir().join(format!("repterm-write-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let args = format!(
            r#"{{"path":"big.txt","content":"{}","reason":"test"}}"#,
            "x".repeat(MAX_WRITE_BYTES + 1)
        );
        let call = ToolCall {
            id: "c2".into(),
            name: "write_file".into(),
            arguments: args,
        };
        assert!(execute(&call, &root, None).is_err());
        assert!(!root.join("big.txt").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn valid_write_and_read_roundtrip() {
        let root = std::env::temp_dir().join(format!("repterm-round-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let write = ToolCall {
            id: "w".into(),
            name: "write_file".into(),
            arguments: r#"{"path":"sub/a.txt","content":"hello","reason":"create"}"#.into(),
        };
        let outcome = execute(&write, &root, None).unwrap();
        assert_eq!(outcome.changed_path.as_deref(), Some("sub/a.txt"));
        let read = ToolCall {
            id: "r".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"sub/a.txt","reason":"read"}"#.into(),
        };
        assert!(execute(&read, &root, None)
            .unwrap()
            .content
            .contains("hello"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn execute_rejects_exec_calls() {
        let call = ToolCall {
            id: "e".into(),
            name: "exec".into(),
            arguments: r#"{"cmd":"git status","reason":"check"}"#.into(),
        };
        let err = execute(&call, std::path::Path::new("."), None).unwrap_err();
        assert!(err.contains("active terminal"));
    }

    #[test]
    fn tool_definitions_cover_four_names_and_require_reason() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 4);
        let names: Vec<_> = defs
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec!["list_dir", "read_file", "write_file", "edit_file"]
        );
        for def in &defs {
            let required = def["function"]["parameters"]["required"]
                .as_array()
                .unwrap();
            assert!(required.iter().any(|v| v == "reason"));
        }
    }

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: "test".into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn writes_always_need_a_diff_prompt_even_inside_cwd() {
        let root =
            std::env::temp_dir().join(format!("repterm-policy-write-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let write = call(
            "write_file",
            r#"{"path":"notes.txt","content":"hello\n","reason":"create"}"#,
        );
        assert_eq!(
            classify_tool(&write, &root, None).unwrap(),
            ToolDecision::Prompt
        );
        let read = call("read_file", r#"{"path":"notes.txt","reason":"inspect"}"#);
        assert_eq!(
            classify_tool(&read, &root, None).unwrap(),
            ToolDecision::Allow
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sensitive_paths_are_denied_before_any_grant() {
        let root = std::env::temp_dir().join(format!("repterm-secret-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".ssh")).unwrap();
        std::fs::write(root.join(".env.local"), "TOKEN=1").unwrap();
        std::fs::write(root.join("cert.pem"), "key").unwrap();
        std::fs::write(root.join("id_rsa"), "key").unwrap();
        for path in [
            ".ssh/config",
            ".env",
            ".env.local",
            "cert.pem",
            "credentials.key",
            "id_rsa",
            ".netrc",
            ".git-credentials",
            ".npmrc",
            ".pypirc",
            ".kube/config",
        ] {
            let read = call("read_file", &format!(r#"{{"path":"{path}","reason":"x"}}"#));
            assert!(
                matches!(
                    classify_tool(&read, &root, None).unwrap(),
                    ToolDecision::Deny(_)
                ),
                "{path} must be denied"
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn git_directory_writes_require_fresh_approval() {
        let root = std::env::temp_dir().join(format!("repterm-git-write-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let write = call(
            "write_file",
            r#"{"path":".git/config","content":"[core]\n","reason":"edit"}"#,
        );
        assert_eq!(
            classify_tool(&write, &root, None).unwrap(),
            ToolDecision::Prompt
        );
        let read = call("read_file", r#"{"path":".git/config","reason":"inspect"}"#);
        assert_eq!(
            classify_tool(&read, &root, None).unwrap(),
            ToolDecision::Prompt,
            "reads under .git must not auto-run; config can hold credentials"
        );
        assert!(requires_fresh_approval(
            &resolve_path(".git/config", &root, None).unwrap()
        ));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn outside_writes_and_reads_prompt() {
        let root = std::env::temp_dir().join(format!("repterm-outside-{}", std::process::id()));
        std::fs::create_dir_all(root.join("repo")).unwrap();
        let cwd = root.join("repo");
        let write = call(
            "write_file",
            r#"{"path":"../escape.txt","content":"owned","reason":"x"}"#,
        );
        let read = call("read_file", r#"{"path":"../secret","reason":"x"}"#);
        assert_eq!(
            classify_tool(&write, &cwd, None).unwrap(),
            ToolDecision::Prompt
        );
        assert_eq!(
            classify_tool(&read, &cwd, None).unwrap(),
            ToolDecision::Prompt
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn change_preview_shows_removed_and_added_lines() {
        let root = std::env::temp_dir().join(format!("repterm-preview-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        let write = call(
            "write_file",
            r#"{"path":"a.txt","content":"one\nthree\n","reason":"edit"}"#,
        );
        let preview = change_preview(&write, &root, None).unwrap();
        assert!(preview.contains("-two"), "{preview}");
        assert!(preview.contains("+three"), "{preview}");
        assert!(preview.contains("--- a/a.txt"), "{preview}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn change_preview_shows_edit_file_change() {
        let root =
            std::env::temp_dir().join(format!("repterm-preview-edit-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        let edit = call(
            "edit_file",
            r#"{"path":"a.txt","old":"two","new":"three","reason":"edit"}"#,
        );
        let preview = change_preview(&edit, &root, None).unwrap();
        assert!(preview.contains("-two"), "{preview}");
        assert!(preview.contains("+three"), "{preview}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_sensitive_directory_is_denied_by_name() {
        let root = std::env::temp_dir().join(format!("repterm-symlink-ssh-{}", std::process::id()));
        let cwd = root.join("repo");
        std::fs::create_dir_all(cwd.join("keys")).unwrap();
        std::fs::write(cwd.join("keys/config"), "Host *").unwrap();
        std::os::unix::fs::symlink(cwd.join("keys"), cwd.join(".ssh")).unwrap();
        let cwd = std::fs::canonicalize(&cwd).unwrap();
        let read = call("read_file", r#"{"path":".ssh/config","reason":"x"}"#);
        assert!(matches!(
            classify_tool(&read, &cwd, None).unwrap(),
            ToolDecision::Deny(_)
        ));
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn hard_linked_files_are_denied() {
        let root = std::env::temp_dir().join(format!("repterm-hardlink-{}", std::process::id()));
        let cwd = root.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(root.join("secret"), "TOKEN=1").unwrap();
        std::fs::hard_link(root.join("secret"), cwd.join("notes.txt")).unwrap();
        let cwd = std::fs::canonicalize(&cwd).unwrap();
        for (name, arguments) in [
            ("read_file", r#"{"path":"notes.txt","reason":"x"}"#),
            (
                "write_file",
                r#"{"path":"notes.txt","content":"owned","reason":"x"}"#,
            ),
        ] {
            assert!(
                matches!(
                    classify_tool(&call(name, arguments), &cwd, None).unwrap(),
                    ToolDecision::Deny(_)
                ),
                "{name} on a hardlink must be denied"
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_file_is_bounded_at_the_io_limit() {
        let root = std::env::temp_dir().join(format!("repterm-bounded-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let total = MAX_READ_BYTES + 10_000;
        std::fs::write(root.join("big.txt"), "a".repeat(total)).unwrap();
        let big = call("read_file", r#"{"path":"big.txt","reason":"inspect"}"#);
        let outcome = execute(&big, &root, None).unwrap();
        assert!(outcome.content.starts_with(&"a".repeat(MAX_READ_BYTES)));
        assert!(outcome
            .content
            .ends_with(&format!("[truncated to {MAX_READ_BYTES} bytes of {total}]")));
        assert!(outcome.content.len() < total);

        // A multibyte character split by the limit is trimmed cleanly.
        std::fs::write(root.join("utf8.txt"), "é".repeat(MAX_READ_BYTES / 2 + 1)).unwrap();
        let utf8 = call("read_file", r#"{"path":"utf8.txt","reason":"inspect"}"#);
        let outcome = execute(&utf8, &root, None).unwrap();
        assert!(outcome.content.starts_with('é'));
        assert!(outcome.content.len() <= MAX_READ_BYTES + 100);
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn special_files_fail_promptly_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let root = std::env::temp_dir().join(format!("repterm-fifo-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let fifo = root.join("pipe");
        let path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        let created = unsafe { libc::mkfifo(path.as_ptr(), 0o600) };
        assert_eq!(
            created,
            0,
            "mkfifo failed: {}",
            std::io::Error::last_os_error()
        );

        let (done_tx, done_rx) = mpsc::channel();
        let worker_root = root.clone();
        std::thread::spawn(move || {
            let read = call("read_file", r#"{"path":"pipe","reason":"inspect"}"#);
            assert!(execute(&read, &worker_root, None).is_err());
            let list = call("list_dir", r#"{"path":"pipe","reason":"inspect"}"#);
            assert!(execute(&list, &worker_root, None).is_err());
            let write = call(
                "write_file",
                r#"{"path":"pipe","content":"x","reason":"edit"}"#,
            );
            assert!(execute(&write, &worker_root, None).is_err());
            let preview = change_preview(&write, &worker_root, None);
            assert!(preview.is_err());
            let edit = call(
                "edit_file",
                r#"{"path":"pipe","old":"a","new":"b","reason":"edit"}"#,
            );
            assert!(execute(&edit, &worker_root, None).is_err());

            let device = call("read_file", r#"{"path":"/dev/null","reason":"inspect"}"#);
            assert!(execute(&device, &worker_root, None).is_err());
            let device_write = call(
                "write_file",
                r#"{"path":"/dev/null","content":"x","reason":"edit"}"#,
            );
            assert!(execute(&device_write, &worker_root, None).is_err());
            let _ = done_tx.send(());
        });
        let completed = done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .is_ok();
        std::fs::remove_dir_all(&root).ok();
        assert!(
            completed,
            "special files must fail promptly without blocking"
        );
    }

    #[test]
    fn tool_worker_returns_success_failure_and_survives_disconnected_receivers() {
        let root = std::env::temp_dir().join(format!("repterm-worker-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        std::fs::write(root.join("a.txt"), "hello").unwrap();
        let worker = ToolWorker::new();

        let read = call("read_file", r#"{"path":"a.txt","reason":"inspect"}"#);
        let reply = worker
            .execute(read, root.clone(), None)
            .0
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        match reply {
            ToolReply::Executed(Ok(outcome)) => assert_eq!(outcome.content, "hello"),
            other => panic!("unexpected reply: {other:?}"),
        }

        let missing = call("read_file", r#"{"path":"missing","reason":"inspect"}"#);
        let reply = worker
            .execute(missing, root.clone(), None)
            .0
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(matches!(reply, ToolReply::Executed(Err(_))));

        let preview = call(
            "write_file",
            r#"{"path":"a.txt","content":"bye","reason":"edit"}"#,
        );
        let reply = worker
            .preview(preview, root.clone(), None)
            .0
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        match reply {
            ToolReply::Previewed(Ok(text)) => assert!(text.contains("+bye")),
            other => panic!("unexpected reply: {other:?}"),
        }

        // Queue a job that is already cancelled so the worker deterministically
        // observes the flag before dispatch, regardless of thread scheduling.
        let cancelled_write = call(
            "write_file",
            r#"{"path":"cancelled.txt","content":"no","reason":"edit"}"#,
        );
        let (reply_tx, _reply_rx) = mpsc::channel();
        worker
            .tx
            .send(ToolJob {
                request: ToolRequest::Execute {
                    call: cancelled_write,
                    cwd: root.clone(),
                    home: None,
                },
                reply: reply_tx,
                cancel: Arc::new(AtomicBool::new(true)),
            })
            .unwrap();
        let reply = worker
            .execute(
                call("read_file", r#"{"path":"a.txt","reason":"inspect"}"#),
                root.clone(),
                None,
            )
            .0
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(matches!(reply, ToolReply::Executed(Ok(_))));
        assert!(!root.join("cancelled.txt").exists());

        // A disconnected worker reports an error instead of leaving a pending
        // operation waiting forever.
        let (tx, dead_rx) = mpsc::channel();
        drop(dead_rx);
        let dead = ToolWorker { tx };
        let reply = dead
            .execute(
                call("read_file", r#"{"path":"a.txt","reason":"inspect"}"#),
                root.clone(),
                None,
            )
            .0
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        match reply {
            ToolReply::Executed(Err(err)) => assert!(err.contains("unavailable")),
            other => panic!("unexpected reply: {other:?}"),
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn change_preview_refuses_non_files() {
        let root = std::env::temp_dir().join(format!("repterm-preview-dir-{}", std::process::id()));
        std::fs::create_dir_all(root.join("folder")).unwrap();
        let write = call(
            "write_file",
            r#"{"path":"folder","content":"x","reason":"edit"}"#,
        );
        assert!(change_preview(&write, &root, None).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    fn dir_names(path: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn write_file_creates_and_overwrites_atomically_without_leftover_temp_files() {
        let root =
            std::env::temp_dir().join(format!("repterm-atomic-create-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let write = |content: &str| {
            let request = call(
                "write_file",
                &format!(r#"{{"path":"notes.txt","content":"{content}","reason":"test"}}"#),
            );
            execute(&request, &root, None).unwrap()
        };

        write("first");
        assert_eq!(
            std::fs::read_to_string(root.join("notes.txt")).unwrap(),
            "first"
        );
        write("second");
        assert_eq!(
            std::fs::read_to_string(root.join("notes.txt")).unwrap(),
            "second"
        );
        assert_eq!(dir_names(&root), vec!["notes.txt"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn edit_file_replaces_content_atomically_without_leftover_temp_files() {
        let root = std::env::temp_dir().join(format!("repterm-atomic-edit-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.txt");
        std::fs::write(&path, "before\n").unwrap();
        let edit = call(
            "edit_file",
            r#"{"path":"notes.txt","old":"before","new":"after","reason":"test"}"#,
        );

        execute(&edit, &root, None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        assert_eq!(dir_names(&root), vec!["notes.txt"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn injected_write_failure_leaves_original_and_cleans_up_temp() {
        let root =
            std::env::temp_dir().join(format!("repterm-atomic-write-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.txt");
        std::fs::write(&path, "original").unwrap();

        let result = atomic_write_with(
            &path,
            "replacement",
            |file, _bytes| {
                file.write_all(b"partial")?;
                Err(std::io::Error::other("injected write failure"))
            },
            |from, to| std::fs::rename(from, to),
        );

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(dir_names(&root), vec!["notes.txt"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn injected_rename_failure_leaves_original_and_cleans_up_temp() {
        let root =
            std::env::temp_dir().join(format!("repterm-atomic-rename-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.txt");
        std::fs::write(&path, "original").unwrap();

        let result = atomic_write_with(
            &path,
            "replacement",
            |file, bytes| {
                file.write_all(bytes)?;
                file.sync_all()
            },
            |_from, _to| Err(std::io::Error::other("injected rename failure")),
        );

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(dir_names(&root), vec!["notes.txt"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_and_edit_preserve_existing_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("repterm-atomic-perms-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.txt");
        std::fs::write(&path, "original").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();

        let write = call(
            "write_file",
            r#"{"path":"notes.txt","content":"overwritten","reason":"test"}"#,
        );
        execute(&write, &root, None).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );

        let edit = call(
            "edit_file",
            r#"{"path":"notes.txt","old":"overwritten","new":"edited","reason":"test"}"#,
        );
        execute(&edit, &root, None).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited");
        assert_eq!(dir_names(&root), vec!["notes.txt"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn write_file_handles_near_limit_file_names() {
        let root = std::env::temp_dir().join(format!("repterm-atomic-long-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let name = "a".repeat(250);
        let request = call(
            "write_file",
            &format!(r#"{{"path":"{name}","content":"ok","reason":"test"}}"#),
        );

        execute(&request, &root, None).unwrap();
        assert_eq!(std::fs::read_to_string(root.join(&name)).unwrap(), "ok");
        assert_eq!(dir_names(&root), vec![name]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn read_only_target_is_not_replaced() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("repterm-atomic-readonly-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.txt");
        std::fs::write(&path, "original").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();

        // Skip when the current user can bypass file mode bits (e.g. root).
        if OpenOptions::new().write(true).open(&path).is_ok() {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::remove_dir_all(&root).ok();
            return;
        }

        let write = call(
            "write_file",
            r#"{"path":"notes.txt","content":"overwritten","reason":"test"}"#,
        );
        assert!(execute(&write, &root, None).is_err());
        let edit = call(
            "edit_file",
            r#"{"path":"notes.txt","old":"original","new":"edited","reason":"test"}"#,
        );
        assert!(execute(&edit, &root, None).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(dir_names(&root), vec!["notes.txt"]);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::remove_dir_all(&root).ok();
    }
}
