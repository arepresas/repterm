use super::Pane;
use crate::notifications::{CommandMarker, MarkerBuffer};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub(super) fn prepare_event_file(id: u64) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(std::env::temp_dir);
    for _ in 0..8 {
        let dir = base.join(format!(
            "repterm-{}-{:016x}",
            std::process::id(),
            event_dir_suffix()
        ));
        match create_private_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&dir);
                return None;
            }
        }
        let path = dir.join(format!("tab-{id}.osc"));
        if create_private_event_file(&path).is_ok() {
            return Some(path);
        }
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    None
}

pub(super) fn event_dir_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut value = nanos ^ ((std::process::id() as u64) << 32);
    value ^= COUNTER
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    value
}

pub(super) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(dir)
    }
}

pub(super) fn create_private_event_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map(|_| ())
    }
}

pub(super) fn remove_event_file(path: &Path) {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir(dir);
    }
}

pub(super) fn read_task_markers(pane: &mut Pane) -> Vec<CommandMarker> {
    let Some(path) = pane.event_path.as_deref() else {
        return Vec::new();
    };
    let markers = read_markers_at(path, &mut pane.event_offset, &mut pane.event_buffer);
    maybe_truncate_event_file(pane);
    markers
}

/// Bound the per-pane OSC event file: it is append-only and `read_markers_at`
/// only advances the offset, so without truncation it grows for the whole
/// pane/session lifetime when notifications are off but execute mode keeps
/// the hooks installed.
const EVENT_FILE_TRUNCATE_BYTES: u64 = 256 * 1024;

pub(super) fn maybe_truncate_event_file(pane: &mut Pane) {
    if pane.event_offset < EVENT_FILE_TRUNCATE_BYTES {
        return;
    }
    let Some(path) = pane.event_path.as_deref() else {
        return;
    };
    // Only truncate when the file contains no unconsumed bytes, so a
    // concurrent shell append between the read and this check is kept.
    let len = std::fs::metadata(path).map(|metadata| metadata.len());
    if len.is_ok_and(|len| len <= pane.event_offset) {
        truncate_event_file(Some(path), &mut pane.event_offset, &mut pane.event_buffer);
    }
}

pub(super) fn read_markers_at(
    path: &Path,
    offset: &mut u64,
    buffer: &mut MarkerBuffer,
) -> Vec<CommandMarker> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    *offset = (*offset).saturating_add(bytes.len() as u64);
    buffer.push(&bytes)
}

pub(super) fn truncate_event_file(
    path: Option<&Path>,
    offset: &mut u64,
    buffer: &mut MarkerBuffer,
) {
    *offset = 0;
    *buffer = MarkerBuffer::default();
    let Some(path) = path else {
        return;
    };
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_len(0);
    }
}

/// Lines injected by the approved-exec wrapper are not user commands. The
/// wrapper's output is captured by the exec path instead, so these markers must
/// not open duplicate command blocks.
pub(super) fn is_exec_wrapper_line(command: &str) -> bool {
    let command = command.trim();
    command.contains("__REPTERM_EXEC_BEGIN_")
        || command.contains("__REPTERM_EXEC_END_")
        || command.starts_with("__repterm_status=$?")
        || command.starts_with("builtin cd -- ")
        || command.starts_with("(exit ")
}

pub(super) fn input_after_marker(
    last_input: Option<SystemTime>,
    marker_time: Option<SystemTime>,
    current: bool,
) -> bool {
    match (last_input, marker_time) {
        (Some(input), Some(written)) => input >= written,
        // If the marker time is unavailable, keep the conservative state.
        (Some(_), None) => current,
        (None, _) => false,
    }
}
