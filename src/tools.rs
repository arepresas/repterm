use crate::gitinfo::expand_home;
use crate::safe_fs;
use lopdf::{Dictionary, Object, StringFormat};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Keep temporary names well below the common 255-byte NAME_MAX limit so
/// writing a file with a near-limit basename still succeeds.
const MAX_TEMP_BASENAME_BYTES: usize = 128;

pub const MAX_READ_BYTES: usize = 65_536;
pub const MAX_WRITE_BYTES: usize = 262_144;
pub const MAX_LIST_ENTRIES: usize = 200;
/// Maximum source PDF size loaded into memory.
pub const MAX_PDF_BYTES: usize = 20 * 1024 * 1024;
/// Maximum number of pages in a PDF accepted by `read_pdf`.
pub const MAX_PDF_PAGES: usize = 200;
/// Maximum size of the complete `read_pdf` tool result, including metadata.
pub const MAX_PDF_TEXT_BYTES: usize = 65_536;
/// Maximum decompressed size of one PDF stream or page content stream.
pub const MAX_PDF_DECOMPRESSED_BYTES: usize = 4 * 1024 * 1024;
/// Maximum decompressed size across all streams in one PDF document.
pub const MAX_PDF_TOTAL_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
/// Wall-clock limit for a single `read_pdf` extraction.
pub const PDF_EXTRACTION_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum queued `read_pdf` requests behind the single reusable PDF worker.
const PDF_EXTRACTION_QUEUE_CAPACITY: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolName {
    ListDir,
    ReadFile,
    ReadPdf,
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
            Self::ReadPdf => "read_pdf",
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
            "read_pdf" => Some(Self::ReadPdf),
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
            "read_pdf",
            "Extract text from a text-based PDF file inside the project; encrypted, malformed, oversized, and image-only/scanned PDFs are rejected (no OCR)",
            json!({
                "path": path,
                "reason": reason,
                "start_page": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional first 1-based page to extract (default 1)"
                },
                "end_page": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional last 1-based page to extract, inclusive (default last page; clamped to the page count)"
                },
            }),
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

fn lexical_path(raw: &str, cwd: &Path, home: Option<&str>) -> PathBuf {
    match expand_home(raw, home) {
        Some(expanded) => normalize(Path::new(&expanded)),
        None => normalize(&cwd.join(raw)),
    }
}

pub fn resolve_path(raw: &str, cwd: &Path, home: Option<&str>) -> Result<PathBuf, String> {
    let path = lexical_path(raw, cwd, home);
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
#[allow(dead_code)]
pub fn classify_tool(
    call: &ToolCall,
    cwd: &Path,
    home: Option<&str>,
) -> Result<ToolDecision, String> {
    classify_tool_with_path(call, cwd, home).map(|(decision, _)| decision)
}

/// Same policy decision as [`classify_tool`], also returning the resolved path
/// that was evaluated. The approval/turn loop binds execution to this exact
/// path so a later symlink swap cannot substitute a different target.
pub fn classify_tool_with_path(
    call: &ToolCall,
    cwd: &Path,
    home: Option<&str>,
) -> Result<(ToolDecision, PathBuf), String> {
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
        return Ok((ToolDecision::Deny(reason), PathBuf::from(raw.clone())));
    }
    let path = resolve_path(&raw, cwd, home)?;
    if let Some(reason) = sensitive_path_reason(&path) {
        return Ok((ToolDecision::Deny(reason), path));
    }
    if let Some(reason) = hardlinked_reason(&path) {
        return Ok((ToolDecision::Deny(reason), path));
    }
    if name.is_write() {
        // A dangling symlink stays unresolved, so the path still looks like it
        // is inside the tab even though the write would follow it elsewhere.
        if has_symlink_component(&path, cwd) {
            return Ok((
                ToolDecision::Deny("writes through symlinks are always denied"),
                path,
            ));
        }
        return Ok((ToolDecision::Prompt, path));
    }
    if requires_fresh_approval(&path) || requires_fresh_approval(Path::new(&raw)) {
        return Ok((ToolDecision::Prompt, path));
    }
    if is_within(&path, cwd) {
        Ok((ToolDecision::Allow, path))
    } else {
        Ok((ToolDecision::Prompt, path))
    }
}

/// Builds a compact before/after preview for the approval card. It is data for
/// the human reviewer and is never written to the audit log.
#[allow(dead_code)]
pub fn change_preview(call: &ToolCall, cwd: &Path, home: Option<&str>) -> Result<String, String> {
    let args: Value = serde_json::from_str(&call.arguments)
        .map_err(|e| format!("Invalid JSON arguments: {e}"))?;
    let raw = string_field(&args, "path")?;
    let path = resolve_path(&raw, cwd, home)?;
    change_preview_for_path(call, cwd, &path)
}

/// Same preview as [`change_preview`], but bound to an already-resolved path
/// from the policy decision so a swap between classification and card render
/// cannot show a different file than the one that will be written.
pub fn change_preview_for_path(call: &ToolCall, cwd: &Path, path: &Path) -> Result<String, String> {
    let name =
        ToolName::from_str(&call.name).ok_or_else(|| format!("Unknown tool: {}", call.name))?;
    let args: Value = serde_json::from_str(&call.arguments)
        .map_err(|e| format!("Invalid JSON arguments: {e}"))?;
    let (before, after) = match name {
        ToolName::WriteFile => {
            let content = string_field(&args, "content")?;
            let before = read_preview_text(path, cwd)?;
            (before, content)
        }
        ToolName::EditFile => {
            let old = string_field(&args, "old")?;
            let new = string_field(&args, "new")?;
            let before = read_preview_text(path, cwd)?;
            let after = before.replacen(&old, &new, 1);
            (before, after)
        }
        _ => return Err("Diff preview is only available for write_file and edit_file".into()),
    };
    Ok(preview_text(&relative_path(path, cwd), &before, &after))
}

/// Reads an existing file for the approval preview without following FIFOs,
/// devices, or files large enough to stall or exhaust the UI thread. The real
/// `write_file`/`edit_file` paths keep their own size checks.
fn read_preview_text(path: &Path, cwd: &Path) -> Result<String, String> {
    match safe_fs::open_read(path, cwd) {
        Ok(file) => {
            let metadata = checked_metadata(&file, "Could not read")?;
            if metadata.len() as usize > MAX_WRITE_BYTES {
                return Err("Diff preview is unavailable for this file".into());
            }
            let mut bytes = Vec::new();
            let mut bounded = file.take(MAX_WRITE_BYTES as u64 + 1);
            bounded
                .read_to_end(&mut bytes)
                .map_err(|e| format!("Could not read: {e}"))?;
            if bytes.len() > MAX_WRITE_BYTES {
                return Err("Diff preview is unavailable for this file".into());
            }
            String::from_utf8(bytes).map_err(|e| format!("File is not valid UTF-8: {e}"))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(format!("Could not read: {err}")),
    }
}

/// Opens, checks, and reads a regular single-link file via its descriptor.
fn checked_metadata(file: &std::fs::File, error_prefix: &str) -> Result<std::fs::Metadata, String> {
    let metadata = file
        .metadata()
        .map_err(|e| format!("{error_prefix}: {e}"))?;
    if !metadata.is_file() {
        return Err(format!("{error_prefix}: not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 {
            return Err(
                "hard-linked files can alias protected paths and are always denied".into(),
            );
        }
    }
    Ok(metadata)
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
fn open_regular_read(path: &Path, cwd: &Path) -> Result<(File, u64), String> {
    let file = safe_fs::open_read(path, cwd).map_err(|e| format!("Could not read: {e}"))?;
    let metadata = checked_metadata(&file, "Could not read")?;
    Ok((file, metadata.len()))
}

/// Reads at most `limit + 1` bytes from a regular UTF-8 file. `truncated` is
/// true when an additional byte existed, so callers never load an arbitrarily
/// large file just to discard the tail.
fn read_bounded_text(path: &Path, cwd: &Path, limit: usize) -> Result<BoundedText, String> {
    let (file, file_len) = open_regular_read(path, cwd)?;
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

fn read_text_limited(path: &Path, cwd: &Path, limit: usize) -> Result<String, String> {
    let read = read_bounded_text(path, cwd, limit)?;
    if read.truncated {
        return Err(format!("File exceeds the limit of {limit} bytes"));
    }
    Ok(read.text)
}

fn read_file(path: &Path, cwd: &Path) -> Result<String, String> {
    let read = read_bounded_text(path, cwd, MAX_READ_BYTES)?;
    if !read.truncated {
        return Ok(read.text);
    }
    Ok(format!(
        "{}\n[truncated to {} bytes of {}]",
        read.text, MAX_READ_BYTES, read.total_len
    ))
}

const ENCRYPTED_PDF_ERROR: &str =
    "Encrypted or password-protected PDFs are not supported; passwords are never requested or stored";
/// Space reserved for the truncation footer so the complete output stays
/// within [`MAX_PDF_TEXT_BYTES`].
const PDF_FOOTER_RESERVE: usize = 192;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PdfPageBounds {
    start: Option<u32>,
    end: Option<u32>,
}

impl PdfPageBounds {
    fn from_args(args: &Value) -> Result<Self, String> {
        let start = optional_page_number(args, "start_page")?;
        let end = optional_page_number(args, "end_page")?;
        if let (Some(start), Some(end)) = (start, end) {
            if start > end {
                return Err(format!(
                    "Invalid page range: start_page ({start}) is greater than end_page ({end})"
                ));
            }
        }
        Ok(Self { start, end })
    }
}

fn optional_page_number(args: &Value, name: &str) -> Result<Option<u32>, String> {
    let Some(value) = args.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let value = value
        .as_u64()
        .filter(|value| (1..=u64::from(u32::MAX)).contains(value))
        .ok_or_else(|| format!("'{name}' must be a positive integer"))?;
    Ok(Some(value as u32))
}

fn read_pdf_source(path: &Path, cwd: &Path) -> Result<Vec<u8>, String> {
    let (file, file_len) = open_regular_read(path, cwd)?;
    if file_len > MAX_PDF_BYTES as u64 {
        return Err(format!(
            "PDF exceeds the {MAX_PDF_BYTES}-byte source file limit"
        ));
    }
    let mut bytes = Vec::with_capacity(file_len as usize);
    file.take(MAX_PDF_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read PDF: {e}"))?;
    if bytes.len() > MAX_PDF_BYTES {
        return Err(format!(
            "PDF exceeds the {MAX_PDF_BYTES}-byte source file limit"
        ));
    }
    Ok(bytes)
}

fn map_pdf_error(err: lopdf::Error) -> String {
    use lopdf::{DecompressError, Error};
    match err {
        Error::Decompress(DecompressError::MemoryLimitExceeded { limit }) => {
            format!("PDF exceeds the {limit}-byte decompression/resource limit")
        }
        Error::Decompress(DecompressError::TooManyFilters { count, limit }) => {
            format!("PDF uses {count} stacked stream filters (limit {limit})")
        }
        other => {
            let message = other.to_string();
            let lower = message.to_ascii_lowercase();
            if lower.contains("password") || lower.contains("encrypt") {
                ENCRYPTED_PDF_ERROR.to_owned()
            } else {
                format!("Could not read PDF: malformed or unsupported PDF document ({message})")
            }
        }
    }
}

fn extract_pdf_page(
    doc: &lopdf::Document,
    page: u32,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<String, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("PDF extraction was cancelled".into());
    }
    if Instant::now() >= deadline {
        return Err("PDF extraction timed out".into());
    }
    let chunks = doc.extract_text_chunks_with_limit(&[page], MAX_PDF_DECOMPRESSED_BYTES);
    let mut text = String::new();
    for chunk in chunks {
        match chunk {
            Ok(fragment) => text.push_str(&fragment),
            Err(err) => {
                return Err(match err {
                    lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                        limit,
                    }) => format!(
                        "PDF page {page} exceeds the {limit}-byte decompression/resource limit"
                    ),
                    lopdf::Error::Decompress(lopdf::DecompressError::TooManyFilters {
                        count,
                        limit,
                    }) => format!(
                        "PDF page {page} uses {count} stacked stream filters (limit {limit})"
                    ),
                    other => map_pdf_error(other),
                });
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("PDF extraction was cancelled".into());
    }
    if Instant::now() >= deadline {
        return Err("PDF extraction timed out".into());
    }
    Ok(normalize_pdf_text(&text))
}

fn normalize_pdf_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        if ch == '\n' || ch == '\t' || !ch.is_control() {
            out.push(ch);
        }
    }
    out.trim_end_matches([' ', '\t', '\n']).to_owned()
}

fn append_utf8_prefix(dst: &mut String, src: &str, max_bytes: usize) -> usize {
    let mut end = src.len().min(max_bytes);
    while end > 0 && !src.is_char_boundary(end) {
        end -= 1;
    }
    dst.push_str(&src[..end]);
    end
}

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0 | 0x0c)
}

fn is_pdf_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn lopdf_decodes_filter(filter: &[u8]) -> bool {
    matches!(
        filter,
        b"FlateDecode"
            | b"Fl"
            | b"BrotliDecode"
            | b"LZWDecode"
            | b"LZW"
            | b"ASCII85Decode"
            | b"A85"
            | b"ASCIIHexDecode"
            | b"AHx"
            | b"RunLengthDecode"
            | b"RL"
    )
}

fn stream_with_filter_prefix(stream: &lopdf::Stream, count: usize) -> lopdf::Stream {
    let mut dict = stream.dict.clone();
    if let Ok(Object::Array(mut filters)) = dict.get(b"Filter").cloned() {
        filters.truncate(count);
        dict.set("Filter", Object::Array(filters));
        if let Ok(Object::Array(mut params)) = dict.get(b"DecodeParms").cloned() {
            params.truncate(count);
            dict.set("DecodeParms", Object::Array(params));
        }
    }
    lopdf::Stream::new(dict, stream.content.clone())
}

/// Finds stream objects and decodes their filters up to a document-wide byte
/// budget before `lopdf` eagerly inflates object/xref streams during loading.
struct PdfStreamScan<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PdfStreamScan<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while self.pos < self.bytes.len() && is_pdf_whitespace(self.bytes[self.pos]) {
                self.pos += 1;
            }
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'%' {
                self.pos += 1;
                while self.pos < self.bytes.len() && !matches!(self.bytes[self.pos], b'\r' | b'\n')
                {
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
    }

    fn skip_literal_string(&mut self) {
        self.pos += 1;
        let mut depth = 1usize;
        while self.pos < self.bytes.len() && depth > 0 {
            match self.bytes[self.pos] {
                b'\\' => self.pos = (self.pos + 2).min(self.bytes.len()),
                b'(' => {
                    depth += 1;
                    self.pos += 1;
                }
                b')' => {
                    depth -= 1;
                    self.pos += 1;
                }
                _ => self.pos += 1,
            }
        }
    }

    fn skip_hex_string(&mut self) {
        self.pos += 1;
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            if byte == b'>' {
                break;
            }
        }
    }

    fn consume(&mut self, token: &[u8]) -> bool {
        if self.bytes[self.pos..].starts_with(token) {
            self.pos += token.len();
            true
        } else {
            false
        }
    }

    fn at_keyword(&self, keyword: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(keyword)
            && self
                .bytes
                .get(self.pos + keyword.len())
                .is_none_or(|byte| is_pdf_whitespace(*byte) || is_pdf_delimiter(*byte))
    }

    fn parse_name(&mut self) -> Option<Vec<u8>> {
        self.skip_ws_and_comments();
        if self.bytes.get(self.pos) != Some(&b'/') {
            return None;
        }
        self.pos += 1;
        let mut name = Vec::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if is_pdf_whitespace(byte) || is_pdf_delimiter(byte) {
                break;
            }
            if byte == b'#' && self.pos + 2 < self.bytes.len() {
                let high = (self.bytes[self.pos + 1] as char).to_digit(16);
                let low = (self.bytes[self.pos + 2] as char).to_digit(16);
                if let (Some(high), Some(low)) = (high, low) {
                    name.push((high * 16 + low) as u8);
                    self.pos += 3;
                    continue;
                }
            }
            name.push(byte);
            self.pos += 1;
        }
        Some(name)
    }

    fn parse_reference_tail(&mut self, object_number: i64) -> Option<Object> {
        let save = self.pos;
        let Ok(object_number) = u32::try_from(object_number) else {
            return None;
        };
        self.skip_ws_and_comments();
        let start = self.pos;
        while self.pos < self.bytes.len()
            && !is_pdf_whitespace(self.bytes[self.pos])
            && !is_pdf_delimiter(self.bytes[self.pos])
        {
            self.pos += 1;
        }
        let generation = std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()
            .and_then(|token| token.parse::<u16>().ok());
        let Some(generation) = generation else {
            self.pos = save;
            return None;
        };
        self.skip_ws_and_comments();
        if self.at_keyword(b"R") {
            self.pos += 1;
            Some(Object::Reference((object_number, generation)))
        } else {
            self.pos = save;
            None
        }
    }

    fn parse_object(&mut self, depth: usize) -> Option<Object> {
        // Keep this above lopdf's own nesting limit so every dictionary the
        // loader accepts is also parsed (and budget-checked) by this scanner.
        if depth > 128 {
            return None;
        }
        self.skip_ws_and_comments();
        let byte = *self.bytes.get(self.pos)?;
        match byte {
            b'<' if self.bytes.get(self.pos + 1) == Some(&b'<') => {
                self.parse_dictionary(depth + 1).map(Object::Dictionary)
            }
            b'<' => {
                self.skip_hex_string();
                Some(Object::String(Vec::new(), StringFormat::Hexadecimal))
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_ws_and_comments();
                    if self.pos >= self.bytes.len() {
                        return None;
                    }
                    if self.bytes[self.pos] == b']' {
                        self.pos += 1;
                        break;
                    }
                    items.push(self.parse_object(depth + 1)?);
                }
                Some(Object::Array(items))
            }
            b'(' => {
                self.skip_literal_string();
                Some(Object::String(Vec::new(), StringFormat::Literal))
            }
            b'/' => self.parse_name().map(Object::Name),
            b')' | b'>' | b']' | b'}' => None,
            _ => {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && !is_pdf_whitespace(self.bytes[self.pos])
                    && !is_pdf_delimiter(self.bytes[self.pos])
                {
                    self.pos += 1;
                }
                if start == self.pos {
                    self.pos += 1;
                    return Some(Object::Null);
                }
                let token = &self.bytes[start..self.pos];
                match token {
                    b"true" => Some(Object::Boolean(true)),
                    b"false" => Some(Object::Boolean(false)),
                    b"null" => Some(Object::Null),
                    _ => {
                        let Ok(text) = std::str::from_utf8(token) else {
                            return Some(Object::Null);
                        };
                        if let Ok(number) = text.parse::<i64>() {
                            Some(
                                self.parse_reference_tail(number)
                                    .unwrap_or(Object::Integer(number)),
                            )
                        } else if let Ok(number) = text.parse::<f64>() {
                            Some(Object::Real(number))
                        } else {
                            Some(Object::Null)
                        }
                    }
                }
            }
        }
    }

    fn parse_dictionary(&mut self, depth: usize) -> Option<Dictionary> {
        if depth > 128 || !self.consume(b"<<") {
            return None;
        }
        let mut dictionary = Dictionary::new();
        loop {
            self.skip_ws_and_comments();
            if self.consume(b">>") {
                return Some(dictionary);
            }
            if self.pos >= self.bytes.len() {
                return None;
            }
            let key = self.parse_name()?;
            let value = self.parse_object(depth + 1)?;
            dictionary.set(key, value);
        }
    }

    fn consume_stream_keyword(&mut self) -> bool {
        if !self.bytes[self.pos..].starts_with(b"stream") {
            return false;
        }
        let mut after = self.pos + b"stream".len();
        while matches!(self.bytes.get(after), Some(b' ' | b'\t')) {
            after += 1;
        }
        match self.bytes.get(after) {
            Some(b'\r') => {
                after += 1;
                if self.bytes.get(after) == Some(&b'\n') {
                    after += 1;
                }
            }
            Some(b'\n') => after += 1,
            _ => return false,
        }
        self.pos = after;
        true
    }

    fn decode_stream(
        &mut self,
        dictionary: Dictionary,
        decoded_total: &mut usize,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<(), String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("PDF extraction was cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("PDF extraction timed out".into());
        }
        let data_start = self.pos;
        let Some(length) = dictionary
            .get(b"Length")
            .ok()
            .and_then(|value| value.as_i64().ok())
            .and_then(|length| usize::try_from(length).ok())
        else {
            return Err(
                "Could not read PDF: malformed or unsupported PDF document (stream has no direct /Length)"
                    .to_owned(),
            );
        };
        let content_end = data_start
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| {
                "Could not read PDF: malformed or unsupported PDF document (invalid stream /Length)"
                    .to_owned()
            })?;
        let mut probe = content_end;
        if self.bytes.get(probe) == Some(&b'\r') {
            probe += 1;
            if self.bytes.get(probe) == Some(&b'\n') {
                probe += 1;
            }
        } else if self.bytes.get(probe) == Some(&b'\n') {
            probe += 1;
        }
        if !self.bytes[probe..].starts_with(b"endstream") {
            return Err(
                "Could not read PDF: malformed or unsupported PDF document (stream /Length does not match data)"
                    .to_owned(),
            );
        }
        let next_pos = probe + b"endstream".len();
        let remaining = MAX_PDF_TOTAL_DECOMPRESSED_BYTES.saturating_sub(*decoded_total);
        let limit = MAX_PDF_DECOMPRESSED_BYTES.min(remaining);
        let stream = lopdf::Stream::new(dictionary, self.bytes[data_start..content_end].to_vec());
        let stream = match stream.filters() {
            Ok(filters) if !filters.is_empty() => {
                let supported = filters
                    .iter()
                    .position(|filter| !lopdf_decodes_filter(filter))
                    .unwrap_or(filters.len());
                if supported == 0 {
                    // The first filter is one lopdf does not decode (for example
                    // an image codec), so neither loading nor text extraction
                    // inflates this stream.
                    self.pos = next_pos;
                    return Ok(());
                }
                if supported < filters.len() {
                    stream_with_filter_prefix(&stream, supported)
                } else {
                    stream
                }
            }
            _ => stream,
        };
        match stream.decompressed_content_with_limit(limit) {
            Ok(data) => {
                *decoded_total += data.len();
            }
            Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                limit,
            })) => {
                if remaining < MAX_PDF_DECOMPRESSED_BYTES {
                    return Err(format!(
                        "PDF exceeds the {MAX_PDF_TOTAL_DECOMPRESSED_BYTES}-byte document-wide decompression/resource limit"
                    ));
                }
                return Err(format!(
                    "PDF exceeds the {limit}-byte decompression/resource limit"
                ));
            }
            Err(lopdf::Error::Decompress(lopdf::DecompressError::TooManyFilters {
                count,
                limit,
            })) => {
                return Err(format!(
                    "PDF uses {count} stacked stream filters (limit {limit})"
                ));
            }
            Err(err) => return Err(map_pdf_error(err)),
        }
        self.pos = next_pos;
        Ok(())
    }
}

fn enforce_pdf_decompression_budget(
    bytes: &[u8],
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(), String> {
    let mut scan = PdfStreamScan::new(bytes);
    let mut decoded_total = 0usize;
    while scan.pos < bytes.len() {
        match bytes[scan.pos] {
            b'%' => scan.skip_ws_and_comments(),
            b'(' => scan.skip_literal_string(),
            b'<' if bytes.get(scan.pos + 1) == Some(&b'<') => {
                // Fail closed: if a dictionary cannot be scanned, a stream it
                // decorates could otherwise bypass the decompression budget and
                // direct-/Length validation that lopdf will later rely on.
                let Some(dictionary) = scan.parse_dictionary(0) else {
                    return Err(
                        "Could not read PDF: malformed or unsupported PDF document (could not scan stream dictionary)"
                            .into(),
                    );
                };
                scan.skip_ws_and_comments();
                if scan.consume_stream_keyword() {
                    scan.decode_stream(dictionary, &mut decoded_total, cancel, deadline)?;
                }
            }
            b'<' => scan.skip_hex_string(),
            _ => scan.pos += 1,
        }
    }
    Ok(())
}

fn extract_pdf_bytes(
    bytes: &[u8],
    label: &str,
    bounds: PdfPageBounds,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<String, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("PDF extraction was cancelled".into());
    }
    if Instant::now() >= deadline {
        return Err("PDF extraction timed out".into());
    }
    enforce_pdf_decompression_budget(bytes, cancel, deadline)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("PDF extraction was cancelled".into());
    }
    if Instant::now() >= deadline {
        return Err("PDF extraction timed out".into());
    }
    let options = lopdf::LoadOptions {
        strict: false,
        max_decompressed_size: Some(MAX_PDF_DECOMPRESSED_BYTES),
        ..lopdf::LoadOptions::default()
    };
    let doc = lopdf::Document::load_mem_with_options(bytes, options).map_err(map_pdf_error)?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err(ENCRYPTED_PDF_ERROR.to_owned());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("PDF extraction was cancelled".into());
    }
    if Instant::now() >= deadline {
        return Err("PDF extraction timed out".into());
    }
    let pages = doc.get_pages();
    let total_pages = pages.len();
    if total_pages == 0 {
        return Err("Could not read PDF: document has no pages".into());
    }
    if total_pages > MAX_PDF_PAGES {
        return Err(format!(
            "PDF has {total_pages} pages, exceeding the limit of {MAX_PDF_PAGES} pages"
        ));
    }
    let total = total_pages as u32;
    let start = bounds.start.unwrap_or(1);
    let end = bounds.end.unwrap_or(total).min(total);
    if start > total {
        return Err(format!(
            "Page range starts at {start}, but the PDF only has {total} page(s)"
        ));
    }
    if end < start {
        return Err(format!(
            "Invalid page range: start_page ({start}) is greater than end_page ({end})"
        ));
    }

    let sanitized_label = label.replace(['\r', '\n'], " ");
    let body_limit = MAX_PDF_TEXT_BYTES.saturating_sub(PDF_FOOTER_RESERVE);
    let mut out = String::new();
    let header =
        format!("PDF: {sanitized_label}\nPages: {total_pages} total, selected {start}-{end}\n");
    let mut truncated_at: Option<(u32, bool)> = None;
    if header.len() <= body_limit {
        out.push_str(&header);
    } else {
        append_utf8_prefix(&mut out, &header, body_limit);
        truncated_at = Some((start, false));
    }

    let mut any_text = false;
    if truncated_at.is_none() {
        for page in start..=end {
            let display = extract_pdf_page(&doc, page, cancel, deadline)?;
            if !display.trim().is_empty() {
                any_text = true;
            }
            let section_header = format!("--- page {page}/{total} ---\n");
            let needed = section_header.len() + display.len() + 1;
            if needed <= body_limit.saturating_sub(out.len()) {
                out.push_str(&section_header);
                out.push_str(&display);
                out.push('\n');
                continue;
            }
            let mut started = false;
            if section_header.len() <= body_limit.saturating_sub(out.len()) {
                out.push_str(&section_header);
                started = true;
                let remaining = body_limit - out.len();
                append_utf8_prefix(&mut out, &display, remaining);
                if out.len() < body_limit && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            truncated_at = Some((page, started));
            break;
        }
    }

    if truncated_at.is_none() && !any_text {
        return Err(
            "PDF has no extractable text; it may be image-only or scanned (OCR is not supported)"
                .into(),
        );
    }
    if let Some((page, started)) = truncated_at {
        let location = if started {
            format!("during page {page}")
        } else {
            format!("before page {page}")
        };
        let footer = format!(
            "\n[truncated at the {MAX_PDF_TEXT_BYTES}-byte output limit {location}; selected pages {start}-{end} of {total_pages} total pages]\n"
        );
        let remaining = MAX_PDF_TEXT_BYTES.saturating_sub(out.len());
        append_utf8_prefix(&mut out, &footer, remaining);
    }
    Ok(out)
}

struct PdfExtractionJob {
    path: PathBuf,
    cwd: PathBuf,
    label: String,
    bounds: PdfPageBounds,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
    reply: Sender<Result<String, String>>,
}

fn pdf_extraction_worker() -> Result<&'static SyncSender<PdfExtractionJob>, String> {
    static WORKER: OnceLock<Result<SyncSender<PdfExtractionJob>, String>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel(PDF_EXTRACTION_QUEUE_CAPACITY);
            std::thread::Builder::new()
                .name("repterm-pdf-extract".to_owned())
                .spawn(move || pdf_extraction_worker_loop(rx))
                .map_err(|err| format!("Could not start PDF extraction: {err}"))?;
            Ok(tx)
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn pdf_extraction_worker_loop(rx: Receiver<PdfExtractionJob>) {
    while let Ok(job) = rx.recv() {
        let result = if job.cancel.load(Ordering::Relaxed) {
            Err("PDF extraction was cancelled".into())
        } else if Instant::now() >= job.deadline {
            Err("PDF extraction timed out".into())
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let bytes = read_pdf_source(&job.path, &job.cwd)?;
                extract_pdf_bytes(&bytes, &job.label, job.bounds, &job.cancel, job.deadline)
            }))
            .unwrap_or_else(|_| {
                Err("Could not read PDF: malformed or unsupported PDF document".into())
            })
        };
        let _ = job.reply.send(result);
    }
}

fn read_pdf_with_timeout(
    path: PathBuf,
    cwd: PathBuf,
    label: String,
    bounds: PdfPageBounds,
    cancel: Arc<AtomicBool>,
    timeout: Duration,
) -> Result<String, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("PDF extraction was cancelled".into());
    }
    if timeout.is_zero() {
        return Err("PDF extraction timed out".into());
    }
    let deadline = Instant::now() + timeout;
    let (reply, rx) = mpsc::channel();
    let job = PdfExtractionJob {
        path,
        cwd,
        label,
        bounds,
        cancel: cancel.clone(),
        deadline,
        reply,
    };
    let sender = pdf_extraction_worker()?;
    match sender.try_send(job) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            return Err("PDF extraction worker is busy; retry shortly".into())
        }
        Err(TrySendError::Disconnected(_)) => {
            return Err("PDF extraction worker is unavailable".into())
        }
    }

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("PDF extraction was cancelled".into());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err("PDF extraction timed out".into());
        }
        let wait = (deadline - now).min(Duration::from_millis(25));
        match rx.recv_timeout(wait) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("PDF extraction failed unexpectedly".into())
            }
        }
    }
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

fn write_file(path: &Path, content: &str, cwd: &Path) -> Result<(), String> {
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "Content exceeds the limit of {} bytes",
            MAX_WRITE_BYTES
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create directory: {e}"))?;
    }
    // TOCTOU anchor: open the destination through safe_fs first so symlink
    // components, hard links, and non-regular targets fail before the atomic
    // rename below. rename(2) replaces the directory entry itself, so it
    // never follows a final-component symlink swapped in after this check.
    match safe_fs::open_write(path, cwd) {
        Ok(file) => {
            checked_metadata(&file, "Could not write")?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("Could not write: {err}")),
    }
    atomic_write(path, content).map_err(|e| format!("Could not write: {e}"))
}

fn edit_file(path: &Path, old: &str, new: &str, cwd: &Path) -> Result<(), String> {
    let text = read_text_limited(path, cwd, MAX_WRITE_BYTES)?;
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
    // Same TOCTOU anchor as write_file: validate the opened inode, then the
    // atomic rename replaces the entry without following a swapped symlink.
    let file = safe_fs::open_edit(path, cwd).map_err(|e| format!("Could not read: {e}"))?;
    checked_metadata(&file, "Could not write")?;
    drop(file);
    atomic_write(path, &updated).map_err(|e| format!("Could not write: {e}"))
}

fn list_dir(path: &Path, cwd: &Path) -> Result<String, String> {
    let mut entries = Vec::new();
    for entry in safe_fs::list_dir(path, cwd).map_err(|e| format!("Could not list: {e}"))? {
        if entry.is_dir {
            entries.push(format!("{}/", entry.name));
        } else {
            entries.push(format!("{} ({})", entry.name, entry.len));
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
        approved_path: Option<PathBuf>,
    },
    Preview {
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
        approved_path: Option<PathBuf>,
    },
}

struct ToolJob {
    request: ToolRequest,
    reply: mpsc::Sender<ToolReply>,
    cancel: Arc<AtomicBool>,
}

/// A single background worker for filesystem tool execution and write-preview
/// generation. The queue and single worker keep slow disks or network mounts
/// off the egui thread without spawning one thread per filesystem call.
/// Cancellation is checked before dispatch, so it skips queued jobs; `read_pdf`
/// hands parsing to a single reusable extraction worker with a bounded queue
/// so it can observe cancellation and its own timeout while parsing without
/// accumulating detached parser threads.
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
                    let cancel = job.cancel.clone();
                    let reply = match job.request {
                        ToolRequest::Execute {
                            call,
                            cwd,
                            home,
                            approved_path,
                        } if call.name == ToolName::ReadPdf.as_str() => {
                            ToolReply::Executed(execute_with_cancel(
                                &call,
                                &cwd,
                                home.as_deref(),
                                approved_path.as_deref(),
                                cancel,
                            ))
                        }
                        ToolRequest::Execute {
                            call,
                            cwd,
                            home,
                            approved_path,
                        } => ToolReply::Executed(execute_approved(
                            &call,
                            &cwd,
                            home.as_deref(),
                            approved_path.as_deref(),
                        )),
                        ToolRequest::Preview {
                            call,
                            cwd,
                            home,
                            approved_path,
                        } => {
                            ToolReply::Previewed(match &approved_path {
                            Some(path) => change_preview_for_path(&call, &cwd, path),
                            None => change_preview(&call, &cwd, home.as_deref()),
                        })
                        }
                    };
                    let _ = job.reply.send(reply);
                }
            })
            .expect("spawn filesystem tool worker");
        Self { tx }
    }

    #[allow(dead_code)]
    pub fn execute(
        &self,
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
    ) -> (Receiver<ToolReply>, Arc<AtomicBool>) {
        self.execute_approved(call, cwd, home, None)
    }

    pub fn execute_approved(
        &self,
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
        approved_path: Option<PathBuf>,
    ) -> (Receiver<ToolReply>, Arc<AtomicBool>) {
        self.send(ToolRequest::Execute {
            call,
            cwd,
            home,
            approved_path,
        })
    }

    #[allow(dead_code)]
    pub fn preview(
        &self,
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
    ) -> (Receiver<ToolReply>, Arc<AtomicBool>) {
        self.preview_approved(call, cwd, home, None)
    }

    pub fn preview_approved(
        &self,
        call: ToolCall,
        cwd: PathBuf,
        home: Option<String>,
        approved_path: Option<PathBuf>,
    ) -> (Receiver<ToolReply>, Arc<AtomicBool>) {
        self.send(ToolRequest::Preview {
            call,
            cwd,
            home,
            approved_path,
        })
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

#[allow(dead_code)]
pub fn execute(call: &ToolCall, cwd: &Path, home: Option<&str>) -> Result<ToolOutcome, String> {
    execute_approved(call, cwd, home, None)
}

/// Executes a tool against an explicit approved path when the caller has one
/// (the turn/approval loop binds the resolved path from its policy decision).
/// Without an explicit path this resolves the raw argument once and refuses a
/// lexical in-tab path that resolves outside the tab through a symlink.
pub fn execute_approved(
    call: &ToolCall,
    cwd: &Path,
    home: Option<&str>,
    approved_path: Option<&Path>,
) -> Result<ToolOutcome, String> {
    execute_with_cancel(
        call,
        cwd,
        home,
        approved_path,
        Arc::new(AtomicBool::new(false)),
    )
}

fn execute_with_cancel(
    call: &ToolCall,
    cwd: &Path,
    home: Option<&str>,
    approved_path: Option<&Path>,
    cancel: Arc<AtomicBool>,
) -> Result<ToolOutcome, String> {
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
    if let Some(reason) = sensitive_path_reason(Path::new(&raw)) {
        return Err(reason.into());
    }
    let cwd_canon =
        std::fs::canonicalize(cwd).map_err(|e| format!("Could not resolve path: {e}"))?;
    let path = match approved_path {
        Some(path) => {
            if !path.is_absolute() {
                return Err("Approved path must be absolute".into());
            }
            path.to_path_buf()
        }
        None => {
            let lexical = lexical_path(&raw, &cwd_canon, home);
            let resolved = resolve_path(&raw, &cwd_canon, home)?;
            if is_within(&lexical, &cwd_canon) && !is_within(&resolved, &cwd_canon) {
                return Err(
                    "Refusing path that escaped the active directory through a symlink".to_owned(),
                );
            }
            resolved
        }
    };
    if let Some(reason) = sensitive_path_reason(&path) {
        return Err(reason.into());
    }
    let (content, changed_path) = match call.name.as_str() {
        "list_dir" => (list_dir(&path, &cwd_canon)?, None),
        "read_file" => (read_file(&path, &cwd_canon)?, None),
        "read_pdf" => {
            let bounds = PdfPageBounds::from_args(&args)?;
            (
                read_pdf_with_timeout(
                    path.clone(),
                    cwd_canon.clone(),
                    raw.clone(),
                    bounds,
                    cancel,
                    PDF_EXTRACTION_TIMEOUT,
                )?,
                None,
            )
        }
        "write_file" => {
            let content = string_field(&args, "content")?;
            write_file(&path, &content, &cwd_canon)?;
            (
                format!("File written: {raw}"),
                Some(relative_path(&path, &cwd_canon)),
            )
        }
        "edit_file" => {
            let old = string_field(&args, "old")?;
            let new = string_field(&args, "new")?;
            edit_file(&path, &old, &new, &cwd_canon)?;
            (
                format!("File modified: {raw}"),
                Some(relative_path(&path, &cwd_canon)),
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

    #[cfg(unix)]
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
    fn tool_definitions_cover_filesystem_names_and_require_reason() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 5);
        let names: Vec<_> = defs
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "list_dir",
                "read_file",
                "read_pdf",
                "write_file",
                "edit_file"
            ]
        );
        for def in &defs {
            let required = def["function"]["parameters"]["required"]
                .as_array()
                .unwrap();
            assert!(required.iter().any(|v| v == "reason"));
        }
        let pdf = defs
            .iter()
            .find(|def| def["function"]["name"] == "read_pdf")
            .unwrap();
        let required = pdf["function"]["parameters"]["required"]
            .as_array()
            .unwrap();
        assert!(!required.iter().any(|v| v == "start_page"));
        assert!(!required.iter().any(|v| v == "end_page"));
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

    #[cfg(unix)]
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

    #[cfg(unix)]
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
            ("read_pdf", r#"{"path":"notes.txt","reason":"x"}"#),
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
            let pdf = call("read_pdf", r#"{"path":"pipe","reason":"inspect"}"#);
            assert!(execute(&pdf, &worker_root, None).is_err());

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
                    approved_path: None,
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

    fn escape_pdf_text(text: &str) -> String {
        text.replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)")
    }

    fn test_pdf_document_with_contents(contents: &[String]) -> lopdf::Document {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal(b"0123456789abcdef"),
                Object::string_literal(b"fedcba9876543210"),
            ]),
        );
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let kids: Vec<Object> = contents
            .iter()
            .map(|content| {
                let contents_id =
                    doc.add_object(Stream::new(dictionary! {}, content.clone().into_bytes()));
                Object::Reference(doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => resources_id,
                    "Contents" => contents_id,
                }))
            })
            .collect();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => contents.len() as i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc
    }

    fn test_pdf_document(pages: &[&str]) -> lopdf::Document {
        let contents: Vec<String> = pages
            .iter()
            .map(|text| {
                format!(
                    "BT\n/F1 12 Tf\n72 720 Td\n({}) Tj\nET\n",
                    escape_pdf_text(text)
                )
            })
            .collect();
        test_pdf_document_with_contents(&contents)
    }

    fn save_pdf(doc: &mut lopdf::Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn test_pdf_bytes(pages: &[&str]) -> Vec<u8> {
        save_pdf(&mut test_pdf_document(pages))
    }

    fn pdf_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "repterm-pdf-{name}-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    #[test]
    fn read_pdf_extracts_multipage_text_with_page_boundaries_and_selection() {
        let root = pdf_root("extract");
        std::fs::write(
            root.join("doc.pdf"),
            test_pdf_bytes(&["Alpha page one", "Beta page two", "Gamma page three"]),
        )
        .unwrap();
        let request = call("read_pdf", r#"{"path":"doc.pdf","reason":"inspect"}"#);
        let content = execute(&request, &root, None).unwrap().content;
        assert!(
            content.starts_with("PDF: doc.pdf\nPages: 3 total, selected 1-3\n"),
            "{content}"
        );
        assert!(
            content.contains("--- page 1/3 ---\nAlpha page one"),
            "{content}"
        );
        assert!(
            content.contains("--- page 2/3 ---\nBeta page two"),
            "{content}"
        );
        assert!(
            content.contains("--- page 3/3 ---\nGamma page three"),
            "{content}"
        );
        assert!(!content.contains("truncated"), "{content}");

        let selected = call(
            "read_pdf",
            r#"{"path":"doc.pdf","reason":"inspect","start_page":2,"end_page":2}"#,
        );
        let content = execute(&selected, &root, None).unwrap().content;
        assert!(
            content.starts_with("PDF: doc.pdf\nPages: 3 total, selected 2-2\n"),
            "{content}"
        );
        assert!(!content.contains("Alpha page one"), "{content}");
        assert!(
            content.contains("--- page 2/3 ---\nBeta page two"),
            "{content}"
        );
        assert!(!content.contains("Gamma page three"), "{content}");

        let clamped = call(
            "read_pdf",
            r#"{"path":"doc.pdf","reason":"inspect","start_page":2,"end_page":99}"#,
        );
        let content = execute(&clamped, &root, None).unwrap().content;
        assert!(content.contains("selected 2-3"), "{content}");
        assert!(content.contains("Gamma page three"), "{content}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_truncates_with_metadata_and_keeps_utf8_boundaries() {
        let root = pdf_root("truncate");
        let first = "a".repeat(40_000);
        let second = "b".repeat(40_000);
        std::fs::write(root.join("long.pdf"), test_pdf_bytes(&[&first, &second])).unwrap();
        let request = call("read_pdf", r#"{"path":"long.pdf","reason":"inspect"}"#);
        let content = execute(&request, &root, None).unwrap().content;
        assert!(content.len() <= MAX_PDF_TEXT_BYTES, "{}", content.len());
        assert!(content.is_char_boundary(content.len()));
        assert!(
            content.contains("Pages: 2 total, selected 1-2"),
            "{content}"
        );
        assert!(
            content.contains(&format!(
                "[truncated at the {MAX_PDF_TEXT_BYTES}-byte output limit during page 2; selected pages 1-2 of 2 total pages]"
            )),
            "{}",
            &content[content.len().saturating_sub(300)..]
        );

        let mut prefix = String::new();
        append_utf8_prefix(&mut prefix, "ééé", 3);
        assert_eq!(prefix, "é");
        let mut prefix = String::new();
        append_utf8_prefix(&mut prefix, "aé", 2);
        assert_eq!(prefix, "a");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_rejects_invalid_arguments_bounds_and_malformed_inputs() {
        let root = pdf_root("invalid");
        std::fs::write(root.join("doc.pdf"), test_pdf_bytes(&["hello"])).unwrap();
        std::fs::write(root.join("bad.pdf"), b"not a pdf at all").unwrap();
        for arguments in [
            r#"{"path":"doc.pdf","reason":"inspect","start_page":0}"#,
            r#"{"path":"doc.pdf","reason":"inspect","end_page":0}"#,
            r#"{"path":"doc.pdf","reason":"inspect","start_page":3,"end_page":2}"#,
            r#"{"path":"doc.pdf","reason":"inspect","start_page":2}"#,
            r#"{"path":"doc.pdf","reason":"inspect","start_page":"two"}"#,
        ] {
            assert!(
                execute(&call("read_pdf", arguments), &root, None).is_err(),
                "{arguments} must be rejected"
            );
        }
        let malformed = execute(
            &call("read_pdf", r#"{"path":"bad.pdf","reason":"x"}"#),
            &root,
            None,
        )
        .unwrap_err();
        assert!(malformed.contains("Could not read PDF"), "{malformed}");
        let missing = execute(
            &call("read_pdf", r#"{"path":"missing.pdf","reason":"x"}"#),
            &root,
            None,
        )
        .unwrap_err();
        assert!(missing.contains("Could not read"), "{missing}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_rejects_encrypted_oversized_page_heavy_and_image_only_pdfs() {
        let root = pdf_root("limits");
        for user_password in ["secret", ""] {
            let mut doc = test_pdf_document(&["classified"]);
            let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V2 {
                document: &doc,
                owner_password: "owner",
                user_password,
                key_length: 128,
                permissions: lopdf::Permissions::all(),
            })
            .unwrap();
            doc.encrypt(&state).unwrap();
            std::fs::write(root.join("encrypted.pdf"), save_pdf(&mut doc)).unwrap();
            let err = execute(
                &call("read_pdf", r#"{"path":"encrypted.pdf","reason":"x"}"#),
                &root,
                None,
            )
            .unwrap_err();
            assert!(err.contains("Encrypted or password-protected"), "{err}");
            assert!(!err.contains("classified"), "{err}");
        }

        let oversized = root.join("oversized.pdf");
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&oversized)
            .unwrap();
        file.set_len(MAX_PDF_BYTES as u64 + 1).unwrap();
        let err = execute(
            &call("read_pdf", r#"{"path":"oversized.pdf","reason":"x"}"#),
            &root,
            None,
        )
        .unwrap_err();
        assert!(err.contains("source file limit"), "{err}");

        let many_pages = vec!["x"; MAX_PDF_PAGES + 1];
        std::fs::write(root.join("many.pdf"), test_pdf_bytes(&many_pages)).unwrap();
        let err = execute(
            &call("read_pdf", r#"{"path":"many.pdf","reason":"x"}"#),
            &root,
            None,
        )
        .unwrap_err();
        assert!(err.contains("exceeding the limit"), "{err}");

        let mut image_only =
            test_pdf_document_with_contents(&["q 100 0 0 100 72 720 cm Q\n".to_owned()]);
        std::fs::write(root.join("image.pdf"), save_pdf(&mut image_only)).unwrap();
        let err = execute(
            &call("read_pdf", r#"{"path":"image.pdf","reason":"x"}"#),
            &root,
            None,
        )
        .unwrap_err();
        assert!(err.contains("no extractable text"), "{err}");
        assert!(err.contains("OCR is not supported"), "{err}");

        let bomb_text = "a".repeat(MAX_PDF_DECOMPRESSED_BYTES + 1_024);
        let bomb_content = format!(
            "BT\n/F1 12 Tf\n72 720 Td\n({}) Tj\nET\n",
            escape_pdf_text(&bomb_text)
        );
        let mut bomb = test_pdf_document_with_contents(&[bomb_content]);
        let page_id = *bomb.get_pages().get(&1).unwrap();
        let content_ids = bomb.get_page_contents(page_id);
        bomb.get_object_mut(content_ids[0])
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .compress()
            .unwrap();
        std::fs::write(root.join("bomb.pdf"), save_pdf(&mut bomb)).unwrap();
        let err = execute(
            &call("read_pdf", r#"{"path":"bomb.pdf","reason":"x"}"#),
            &root,
            None,
        )
        .unwrap_err();
        assert!(err.contains("decompression/resource limit"), "{err}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_enforces_document_wide_decompression_budget() {
        use lopdf::{dictionary, Stream};
        let root = pdf_root("total-budget");
        let mut doc = test_pdf_document(&["Safe text"]);
        let per_stream = MAX_PDF_DECOMPRESSED_BYTES - 1024 * 1024;
        let stream_count = MAX_PDF_TOTAL_DECOMPRESSED_BYTES / per_stream + 1;
        let mut font = Stream::new(
            dictionary! { "Type" => "FontFile2" },
            vec![b'a'; per_stream],
        );
        font.compress().unwrap();
        for _ in 0..stream_count {
            doc.add_object(font.clone());
        }
        let bytes = save_pdf(&mut doc);
        assert!(bytes.len() < MAX_PDF_BYTES);
        std::fs::write(root.join("many-streams.pdf"), bytes).unwrap();
        let err = execute(
            &call(
                "read_pdf",
                r#"{"path":"many-streams.pdf","reason":"inspect"}"#,
            ),
            &root,
            None,
        )
        .unwrap_err();
        assert!(
            err.contains("document-wide decompression/resource limit"),
            "{err}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_scans_streams_with_deeply_nested_dictionaries() {
        use lopdf::{dictionary, Object, Stream};
        let root = pdf_root("nested-dict");
        let mut doc = test_pdf_document(&["Safe text"]);
        // An unused key nested 80 arrays deep is within lopdf's parsing limit.
        // A scanner with a lower limit would skip this stream, letting lopdf
        // inflate it later and bypass the document-wide budget.
        let mut nested = Object::Array(Vec::new());
        for _ in 0..80 {
            nested = Object::Array(vec![nested]);
        }
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "FontFile2",
                "Unused" => nested,
            },
            vec![b'a'; MAX_PDF_DECOMPRESSED_BYTES + 1024],
        );
        stream.compress().unwrap();
        doc.add_object(stream);
        let bytes = save_pdf(&mut doc);
        std::fs::write(root.join("nested.pdf"), bytes).unwrap();
        let err = execute(
            &call("read_pdf", r#"{"path":"nested.pdf","reason":"inspect"}"#),
            &root,
            None,
        )
        .unwrap_err();
        assert!(err.contains("decompression/resource limit"), "{err}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_rejects_indirect_stream_length_with_embedded_endstream_marker() {
        use lopdf::{dictionary, Object, Stream};
        let root = pdf_root("indirect-length");
        let mut doc = test_pdf_document(&["Safe text"]);
        let payload = format!("prefix endstream {} suffix", "x".repeat(64));
        let stream_id = doc.add_object(Stream::new(
            dictionary! { "Type" => "FontFile2" },
            payload.into_bytes(),
        ));
        let length = doc
            .get_object(stream_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .len() as i64;
        let length_id = doc.add_object(Object::Integer(length));
        doc.get_object_mut(stream_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .set("Length", Object::Reference(length_id));
        let bytes = save_pdf(&mut doc);
        assert!(bytes
            .windows(b"endstream ".len())
            .any(|window| window == b"endstream "));
        std::fs::write(root.join("indirect.pdf"), bytes).unwrap();
        let err = execute(
            &call("read_pdf", r#"{"path":"indirect.pdf","reason":"inspect"}"#),
            &root,
            None,
        )
        .unwrap_err();
        assert!(err.contains("no direct /Length"), "{err}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_times_out_and_honors_cancellation() {
        let root = pdf_root("cancel");
        std::fs::write(root.join("doc.pdf"), test_pdf_bytes(&["hello"])).unwrap();
        let err = read_pdf_with_timeout(
            root.join("doc.pdf"),
            root.clone(),
            "doc.pdf".into(),
            PdfPageBounds::default(),
            Arc::new(AtomicBool::new(false)),
            Duration::ZERO,
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");

        let bytes = test_pdf_bytes(&["hello"]);
        let cancelled = AtomicBool::new(true);
        let err = extract_pdf_bytes(
            &bytes,
            "doc.pdf",
            PdfPageBounds::default(),
            &cancelled,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");

        let err = read_pdf_with_timeout(
            root.join("doc.pdf"),
            root.clone(),
            "doc.pdf".into(),
            PdfPageBounds::default(),
            Arc::new(AtomicBool::new(true)),
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_uses_the_existing_path_policy() {
        let root = pdf_root("policy");
        let cwd = root.join("repo");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        let cwd = std::fs::canonicalize(&cwd).unwrap();
        std::fs::write(root.join("outside.pdf"), test_pdf_bytes(&["outside"])).unwrap();
        std::fs::write(cwd.join("inside.pdf"), test_pdf_bytes(&["inside"])).unwrap();
        std::fs::write(cwd.join(".git/secret.pdf"), test_pdf_bytes(&["git"])).unwrap();

        let inside = call("read_pdf", r#"{"path":"inside.pdf","reason":"x"}"#);
        assert_eq!(
            classify_tool(&inside, &cwd, None).unwrap(),
            ToolDecision::Allow
        );
        let outside = call("read_pdf", r#"{"path":"../outside.pdf","reason":"x"}"#);
        assert_eq!(
            classify_tool(&outside, &cwd, None).unwrap(),
            ToolDecision::Prompt
        );
        let git = call("read_pdf", r#"{"path":".git/secret.pdf","reason":"x"}"#);
        assert_eq!(
            classify_tool(&git, &cwd, None).unwrap(),
            ToolDecision::Prompt
        );
        let sensitive = call("read_pdf", r#"{"path":".ssh/id.pdf","reason":"x"}"#);
        assert!(matches!(
            classify_tool(&sensitive, &cwd, None).unwrap(),
            ToolDecision::Deny(_)
        ));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("outside.pdf"), cwd.join("escape.pdf")).unwrap();
            let escape = call("read_pdf", r#"{"path":"escape.pdf","reason":"x"}"#);
            assert_eq!(
                classify_tool(&escape, &cwd, None).unwrap(),
                ToolDecision::Prompt
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_pdf_ignores_scripts_actions_and_attachments() {
        use lopdf::{dictionary, Object, StringFormat};
        let root = pdf_root("active");
        let mut doc = test_pdf_document(&["Safe page text"]);
        let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let attachment_id = doc.add_object(lopdf::Stream::new(
            dictionary! { "Type" => "EmbeddedFile" },
            b"attachment-secret-marker".to_vec(),
        ));
        let script_id = doc.add_object(dictionary! {
            "S" => "JavaScript",
            "JS" => Object::String(b"script-secret-marker".to_vec(), StringFormat::Literal),
        });
        let filespec_id = doc.add_object(dictionary! {
            "Type" => "Filespec",
            "F" => Object::string_literal("payload.txt"),
            "EF" => dictionary! { "F" => attachment_id },
        });
        let names_id = doc.add_object(dictionary! {
            "EmbeddedFiles" => dictionary! {
                "Names" => vec![Object::string_literal("payload.txt"), filespec_id.into()],
            },
        });
        let catalog = doc
            .get_object_mut(catalog_id)
            .unwrap()
            .as_dict_mut()
            .unwrap();
        catalog.set("Names", Object::Reference(names_id));
        catalog.set("OpenAction", Object::Reference(script_id));
        std::fs::write(root.join("active.pdf"), save_pdf(&mut doc)).unwrap();

        let content = execute(
            &call("read_pdf", r#"{"path":"active.pdf","reason":"x"}"#),
            &root,
            None,
        )
        .unwrap()
        .content;
        assert!(content.contains("Safe page text"), "{content}");
        assert!(!content.contains("script-secret-marker"), "{content}");
        assert!(!content.contains("attachment-secret-marker"), "{content}");
        std::fs::remove_dir_all(&root).ok();
    }
}
