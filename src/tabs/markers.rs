use super::Pane;
use crate::notifications::{CommandMarker, MarkerBuffer};
use crate::shell::{
    bash_wrapper_rcfile, history_setup_command, notification_setup_command, shell_name,
    zsh_wrapper_files, ZSH_WRAPPER_RC_STARTED_FILE, ZSH_WRAPPER_READY_FILE,
    ZSH_WRAPPER_STARTED_FILE,
};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How long a zsh pane waits for the spawn-time wrapper to prove it loaded
/// before typing the hook setup into the PTY as a fallback.
const ZSH_WRAPPER_VERIFY_TIMEOUT: Duration = Duration::from_secs(2);

fn hook_runtime_base() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(std::env::temp_dir)
}

pub(super) fn prepare_event_file(id: u64) -> Option<PathBuf> {
    let base = hook_runtime_base();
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

/// Shell startup setup prepared before the PTY process starts, so the hook
/// commands load at shell startup instead of being typed into the terminal
/// (where the shell echoes them above the first prompt).
#[derive(Default)]
pub(super) struct SpawnSetup {
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    /// Private wrapper directory owned by the pane when there is no event
    /// directory to place it in.
    pub setup_dir: Option<PathBuf>,
    /// History + hook setup are fully handled at spawn; skip the PTY writes.
    pub setup_at_spawn: bool,
    /// The OSC 133 hooks are active as soon as the pane is spawned.
    pub hooks_at_spawn: bool,
    /// A zsh wrapper still needs to prove it loaded before hooks are active.
    pub pending_hooks: Option<PendingHookCheck>,
}

#[derive(Clone)]
pub(super) struct PendingHookCheck {
    /// Ready marker written after the hook setup has run.
    pub marker: PathBuf,
    /// Marker proving the wrapper entered shell startup, even while a slow
    /// user `.zshenv` or `.zprofile` is still running.
    pub started: PathBuf,
    /// Marker proving `.zshrc` began running. While it exists without the
    /// ready marker, an early prompt does not prove startup finished.
    pub rc_started: PathBuf,
    pub deadline: Instant,
    pub fallback: String,
    /// Startup or busy retries already spent waiting before falling back.
    pub retries: u8,
}

pub(super) fn initial_zdotdir(
    backend_env: &HashMap<String, String>,
    home_unset: bool,
) -> (PathBuf, bool) {
    if let Some(value) = backend_env.get("ZDOTDIR") {
        return (PathBuf::from(value), true);
    } else if let Some(value) = std::env::var_os("ZDOTDIR") {
        return (PathBuf::from(value), true);
    }
    if !home_unset {
        if let Some(value) = backend_env.get("HOME") {
            if !value.is_empty() {
                return (PathBuf::from(value), false);
            }
        } else if let Some(value) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            return (PathBuf::from(value), false);
        }
    }
    (PathBuf::new(), false)
}

fn bash_rcfile_dir(event_path: Option<&Path>) -> Option<(PathBuf, bool)> {
    if let Some(dir) = event_path.and_then(|path| path.parent()) {
        return Some((dir.to_path_buf(), false));
    }
    // No event file (prompt hooks off): the rcfile still needs a private
    // directory, which the pane owns and removes on close.
    let base = hook_runtime_base();
    for _ in 0..8 {
        let dir = base.join(format!(
            "repterm-{}-{:016x}",
            std::process::id(),
            event_dir_suffix()
        ));
        match create_private_dir(&dir) {
            Ok(()) => return Some((dir, true)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Prepares spawn-time setup for a pane: zsh gets a wrapper `ZDOTDIR` dir,
/// bash gets `--rcfile`, fish gets `-C`. On any failure the defaults are
/// returned and the caller falls back to writing the setup to the PTY.
pub(super) fn prepare_spawn_setup(
    shell: &str,
    event_path: Option<&Path>,
    backend_env: &HashMap<String, String>,
    zdotdir_unset: bool,
    home_unset: bool,
) -> SpawnSetup {
    let mut setup = SpawnSetup::default();
    match shell_name(shell) {
        "bash" => {
            let hooks = event_path.and_then(|path| notification_setup_command(shell, path));
            let history = history_setup_command(shell);
            let Some((dir, private)) = bash_rcfile_dir(event_path) else {
                return setup;
            };
            let rcfile = dir.join("bashrc.repterm");
            let contents = bash_wrapper_rcfile(history.as_deref(), hooks.as_deref());
            if std::fs::write(&rcfile, contents).is_ok() {
                setup.args = vec!["--rcfile".to_owned(), rcfile.to_string_lossy().into_owned()];
                setup.setup_at_spawn = true;
                setup.hooks_at_spawn = hooks.is_some();
                if private {
                    setup.setup_dir = Some(dir);
                }
            } else if private {
                remove_setup_dir(&dir);
            }
        }
        "zsh" => {
            // A project environment may unset ZDOTDIR, which `env -u`
            // applies after our injected environment. Let the PTY fallback
            // install the hooks instead of reporting a wrapper that never
            // loads.
            if zdotdir_unset {
                return setup;
            }
            let Some(path) = event_path else { return setup };
            let Some(hooks) = notification_setup_command(shell, path) else {
                return setup;
            };
            let Some(dir) = path.parent() else {
                return setup;
            };
            let (initial, was_set) = initial_zdotdir(backend_env, home_unset);
            let written = zsh_wrapper_files(dir, &initial, was_set, &hooks)
                .iter()
                .all(|(name, contents)| std::fs::write(dir.join(name), contents).is_ok());
            if written {
                setup
                    .env
                    .insert("ZDOTDIR".to_owned(), dir.to_string_lossy().into_owned());
                setup.setup_at_spawn = true;
                setup.pending_hooks = Some(PendingHookCheck {
                    marker: dir.join(ZSH_WRAPPER_READY_FILE),
                    started: dir.join(ZSH_WRAPPER_STARTED_FILE),
                    rc_started: dir.join(ZSH_WRAPPER_RC_STARTED_FILE),
                    deadline: Instant::now() + ZSH_WRAPPER_VERIFY_TIMEOUT,
                    fallback: hooks,
                    retries: 0,
                });
            }
        }
        "fish" => {
            if let Some(hooks) = event_path.and_then(|path| notification_setup_command(shell, path))
            {
                setup.args = vec!["-C".to_owned(), hooks];
                setup.setup_at_spawn = true;
                setup.hooks_at_spawn = true;
            }
        }
        _ => {}
    }
    setup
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

const WRAPPER_FILES: [&str; 7] = [
    ".zshenv",
    ".zprofile",
    ".zshrc",
    "bashrc.repterm",
    ZSH_WRAPPER_READY_FILE,
    ZSH_WRAPPER_STARTED_FILE,
    ZSH_WRAPPER_RC_STARTED_FILE,
];

fn remove_wrapper_files(dir: &Path) {
    for name in WRAPPER_FILES {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

pub(super) fn remove_event_file(path: &Path) {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        remove_wrapper_files(dir);
        let _ = std::fs::remove_dir(dir);
    }
}

pub(super) fn remove_setup_dir(dir: &Path) {
    remove_wrapper_files(dir);
    let _ = std::fs::remove_dir(dir);
}

pub(super) fn cleanup_pane_files(event_path: Option<&Path>, setup_dir: Option<&Path>) {
    if let Some(path) = event_path {
        remove_event_file(path);
    }
    if let Some(dir) = setup_dir {
        remove_setup_dir(dir);
    }
}

fn is_generated_hook_dir_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("repterm-") else {
        return false;
    };
    let Some((pid, suffix)) = rest.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && pid.len() <= 20
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && suffix.len() == 16
        && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Returns the generated runtime directory basename that owns a pane's hook
/// files. Persisting the basename lets a restored attached pane clean up the
/// previous process's hook directory without trusting an arbitrary path from
/// the saved session file.
pub(super) fn hook_dir_name(event_path: Option<&Path>, setup_dir: Option<&Path>) -> Option<String> {
    let dir = event_path.and_then(Path::parent).or(setup_dir)?;
    let name = dir.file_name()?.to_str()?;
    is_generated_hook_dir_name(name).then(|| name.to_owned())
}

fn is_event_file_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("tab-") else {
        return false;
    };
    let Some(id) = rest.strip_suffix(".osc") else {
        return false;
    };
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// Removes a persisted hook directory after validating that the name and
/// directory still belong to the current user under repterm's runtime base.
pub(super) fn cleanup_hook_dir_name(name: &str) {
    if !is_generated_hook_dir_name(name) {
        return;
    }
    let dir = hook_runtime_base().join(name);
    let metadata = match std::fs::symlink_metadata(&dir) {
        Ok(metadata) => metadata,
        Err(_) => return,
    };
    if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: geteuid has no preconditions and never fails.
        let uid = unsafe { libc::geteuid() };
        if metadata.uid() != uid || metadata.permissions().mode() & 0o777 != 0o700 {
            return;
        }
    }
    remove_wrapper_files(&dir);
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            if file_name.to_str().is_some_and(is_event_file_name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir(&dir);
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
    command.starts_with("__REPTERM_EXEC_BEGIN_")
        || command.starts_with("__REPTERM_EXEC_END_")
        || command.starts_with("builtin printf '\\n__REPTERM_EXEC_BEGIN_")
        || command.starts_with("builtin printf '\\n__REPTERM_EXEC_END_")
        || command.starts_with("__repterm_status=$?")
        || command.starts_with("(exit \"$__repterm_status\")")
        || (command.starts_with("builtin cd -- ") && command.contains(" && eval "))
}

/// Prompt-hook setup commands are shell input rather than user history. Match
/// only the generated setup forms so user commands that merely mention the
/// hook names or `REPTERM_EVENTS` stay searchable.
pub(super) fn is_prompt_hook_setup_line(command: &str) -> bool {
    let command = command.trim_start();
    command.starts_with("REPTERM_EVENTS=")
        || command.starts_with("set -g REPTERM_EVENTS ")
        || matches!(
            command.trim_end(),
            "__repterm_preexec" | "__repterm_precmd" | "__repterm_prompt_done"
        )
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
