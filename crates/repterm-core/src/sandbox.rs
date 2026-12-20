//! Opt-in kernel sandbox for agent commands.
//!
//! Agent commands run in an isolated ephemeral PTY owned by the chat turn,
//! not in the user's terminal pane. When this sandbox is required they are
//! wrapped in Bubblewrap on Linux. Bubblewrap uses kernel namespaces and bind
//! mounts, so filesystem writes, network access, the home directory, the
//! environment, and process visibility are enforced by the kernel instead of
//! by the string policy.
//!
//! The sandbox is deliberately fail-closed: if it is required and Bubblewrap
//! cannot be found, [`SandboxConfig::wrap`] returns an error and the caller must
//! not run the command. There is no silent fallback to an unsandboxed run.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// Bubblewrap executable name looked up on `PATH`.
pub const BWRAP_BINARY: &str = "bwrap";

/// Upper bound for each fresh tmpfs mount. Without a limit a sandboxed
/// command could fill host RAM through `/tmp` or the masked home directory.
const TMPFS_SIZE_BYTES: u64 = 64 * 1024 * 1024;

/// Paths that must stay masked after the writable workspace bind. Bubblewrap
/// applies mounts in argument order, so binding an ancestor of one of these
/// paths would re-expose host runtime state.
const RUNTIME_PATHS: &[&str] = &["/tmp", "/run", "/var/run"];

/// Environment variable names set by the sandbox itself. A configured
/// passthrough may not override these.
const BASE_ENV: &[&str] = &[
    "PATH", "HOME", "TMPDIR", "TERM", "SHELL", "PWD", "USER", "LOGNAME", "LANG", "LC_ALL",
];

/// Host values copied verbatim when present. They are operational, not
/// credentials, and an empty value is omitted so it cannot override a locale or
/// terminal default.
const OPTIONAL_ENV: &[&str] = &["USER", "LOGNAME", "LANG", "LC_ALL"];

/// Variables that can change how the inner shell starts or loads code. They are
/// never passed through from the user's environment, even when configured.
const DANGEROUS_ENV: &[&str] = &[
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
    "PROMPT_COMMAND",
    "PS4",
    "SHELLOPTS",
    "BASHOPTS",
    "IFS",
    "CDPATH",
    "GLOBIGNORE",
];

/// Substrings that make an environment variable name look like a credential.
/// Configured passthrough names are ignored instead of leaking secrets.
const SECRET_ENV_MARKERS: &[&str] = &[
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PASS",
    "PASSWD",
    "CREDS",
    "CREDENTIAL",
    "PRIVATE",
    "API_KEY",
    "ACCESS_KEY",
    "AUTH",
    "SESSION",
    "COOKIE",
    "PWD",
];

/// User-controlled sandbox configuration. Defaults are the safe ones: the
/// sandbox is off until enabled, network is blocked, and no extra environment
/// variables are passed through.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxConfig {
    /// Require Bubblewrap for agent commands. When false, commands run as they
    /// did before this feature existed.
    pub required: bool,
    /// Allow the sandbox to share the host network namespace.
    pub network: bool,
    /// Extra environment variable names to copy into the sandbox. Unsafe names
    /// are ignored; see [`is_safe_env_name`].
    pub env: Vec<String>,
}

/// Result of checking whether the configured sandbox can be established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SandboxStatus {
    /// Sandboxing is not requested.
    Disabled,
    /// Bubblewrap was found and a command can be wrapped.
    Ready(PathBuf),
    /// Sandboxing is required but cannot be established.
    Unavailable(String),
}

impl SandboxStatus {
    /// Short, user-facing text for the approval card.
    pub fn label(&self, network: bool) -> String {
        match self {
            Self::Disabled => "off (runs unsandboxed as your user)".to_owned(),
            Self::Ready(_) if network => "bubblewrap (network allowed)".to_owned(),
            Self::Ready(_) => "bubblewrap (network blocked)".to_owned(),
            Self::Unavailable(reason) => {
                format!("required but unavailable: {reason}; the command will not run")
            }
        }
    }
}

/// Why a required sandbox could not be established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SandboxError {
    Unavailable(String),
    /// The active tab directory is a runtime path that cannot be both the
    /// writable workspace and safely masked.
    UnsupportedWorkspace(String),
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) | Self::UnsupportedWorkspace(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for SandboxError {}

impl SandboxConfig {
    /// Resolves the Bubblewrap binary or reports why the sandbox is unavailable.
    pub fn status(&self) -> SandboxStatus {
        if !self.required {
            return SandboxStatus::Disabled;
        }
        #[cfg(target_os = "linux")]
        {
            match find_bwrap() {
                Some(path) => SandboxStatus::Ready(path),
                None => SandboxStatus::Unavailable(
                    "bubblewrap (bwrap) was not found on PATH".to_owned(),
                ),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            SandboxStatus::Unavailable("kernel sandboxing is only supported on Linux".to_owned())
        }
    }

    /// Short text for the approval card, for example
    /// `bubblewrap (network blocked)` or `off (runs unsandboxed as your user)`.
    pub fn label(&self) -> String {
        self.status().label(self.network)
    }

    /// Wraps a command for the PTY. With the sandbox disabled the command is
    /// returned unchanged. With it required, a missing Bubblewrap returns an
    /// error so the caller can fail closed.
    pub fn wrap(&self, command: &str, cwd: &Path, shell: &str) -> Result<String, SandboxError> {
        self.wrap_with_status(self.status(), command, cwd, shell)
    }

    /// Wraps with an already-resolved status. Callers normally use
    /// [`Self::wrap`]; tests use this to exercise the fail-closed path without
    /// mutating the process-wide `PATH`.
    pub fn wrap_with_status(
        &self,
        status: SandboxStatus,
        command: &str,
        cwd: &Path,
        shell: &str,
    ) -> Result<String, SandboxError> {
        match status {
            SandboxStatus::Disabled => Ok(command.to_owned()),
            SandboxStatus::Ready(bwrap) => self.wrap_with(&bwrap, command, cwd, shell),
            SandboxStatus::Unavailable(reason) => Err(SandboxError::Unavailable(reason)),
        }
    }

    /// Builds the Bubblewrap command line. Kept separate from [`Self::wrap`] so
    /// tests can pass a fixed binary path instead of mutating the process-wide
    /// `PATH`.
    pub fn wrap_with(
        &self,
        bwrap: &Path,
        command: &str,
        cwd: &Path,
        shell: &str,
    ) -> Result<String, SandboxError> {
        validate_workspace(cwd)?;
        let cwd = cwd.to_path_buf();
        let cwd_text = cwd.display().to_string();
        let shell = shell.trim();
        let shell = if shell.is_empty() {
            "/bin/sh".to_owned()
        } else {
            resolve_program(shell)
        };
        let shell = shell.as_str();
        let homes = resolved_homes();
        if homes.is_empty() {
            return Err(SandboxError::Unavailable(
                "could not determine the home directory to hide".to_owned(),
            ));
        }
        let env_home = homes.first().map(PathBuf::as_path);
        let mut mask_order: Vec<&PathBuf> = homes.iter().collect();
        mask_order.sort_by_key(|path| path.components().count());

        let mut args: Vec<String> = vec![
            "--die-with-parent".to_owned(),
            // Detach the sandbox from the controlling terminal so a sandboxed
            // command cannot inject keystrokes into the parent shell with
            // TIOCSTI. `--die-with-parent` keeps cancellation working because
            // the foreground `bwrap` process still receives SIGINT.
            "--new-session".to_owned(),
            "--unshare-all".to_owned(),
            // Match the repro baseline: a nested user namespace could remount
            // tmpfs/overlays inside the sandbox, so block it explicitly.
            "--unshare-user".to_owned(),
            "--disable-userns".to_owned(),
            "--cap-drop".to_owned(),
            "ALL".to_owned(),
            "--ro-bind".to_owned(),
            "/".to_owned(),
            "/".to_owned(),
        ];
        push_runtime_masks(&mut args);
        if self.network {
            // `--unshare-all` includes the network namespace; restore it only
            // when the user explicitly opted in.
            args.push("--share-net".to_owned());
        }

        // Hide every home directory behind an empty tmpfs. Mask both the
        // account home from passwd and $HOME: if they differ, leaving either
        // exposed would let the command read private files as the same uid.
        // A workspace inside home is re-created and bind-mounted below, so it
        // stays writable.
        let mut created = HashSet::new();
        let mut masked: Vec<PathBuf> = Vec::new();
        for home in &mask_order {
            let home = home.as_path();
            if home == Path::new("/tmp") {
                continue;
            }
            let under_tmp = home.starts_with("/tmp");
            let covered = under_tmp
                || masked
                    .iter()
                    .any(|parent| home.starts_with(parent.as_path()));
            if !covered {
                push_sized_tmpfs(&mut args, home);
                masked.push(home.to_path_buf());
            }
            if under_tmp {
                // /tmp is already an empty tmpfs; create the home path inside
                // it instead of mounting a second tmpfs over it.
                add_missing_dirs(&mut args, &mut created, Path::new("/tmp"), home);
            }
            add_missing_dirs(&mut args, &mut created, home, &cwd);
        }
        add_missing_dirs(&mut args, &mut created, Path::new("/tmp"), &cwd);

        // The approved tab directory is the only host path that is writable.
        push_path_arg(&mut args, "--bind", &cwd);
        args.push(cwd_text.clone());
        // bwrap applies mounts in argument order, so a workspace bind of `/`
        // (or another ancestor of a runtime path) overmounts the masks above
        // and re-exposes host runtime sockets and `/proc`. Re-apply every mask
        // that the bind covered.
        push_exposed_runtime_masks(&mut args, &cwd);
        // If the workspace is an ancestor of a home (for example /home or /),
        // the bind above re-exposed the host home tree. Hide it again so the
        // temporary home tmpfs survives the workspace bind.
        let mut remasked: Vec<PathBuf> = Vec::new();
        let mut recreated = HashSet::new();
        for home in &mask_order {
            let home = home.as_path();
            if !(home.starts_with(&cwd) && home != cwd.as_path()) {
                continue;
            }
            if home.starts_with("/tmp") && !cwd.starts_with("/tmp") {
                // The workspace covers /tmp, so the runtime mask above mounted
                // a fresh /tmp tmpfs over the host tree; recreate the home
                // directory for --setenv HOME.
                add_missing_dirs(&mut args, &mut recreated, Path::new("/tmp"), home);
                continue;
            }
            if remasked
                .iter()
                .any(|parent| home.starts_with(parent.as_path()))
            {
                continue;
            }
            push_sized_tmpfs(&mut args, home);
            remasked.push(home.to_path_buf());
        }
        // `/etc/resolv.conf` is commonly a symlink into `/run`, which is masked
        // above. When network access is explicitly allowed, bind the resolved
        // file back so DNS keeps working instead of silently breaking.
        if self.network {
            if let Ok(resolv) = std::fs::canonicalize("/etc/resolv.conf") {
                if RUNTIME_PATHS
                    .iter()
                    .any(|runtime| resolv.starts_with(*runtime))
                {
                    push_path_arg(&mut args, "--ro-bind", &resolv);
                    args.push(resolv.display().to_string());
                }
            }
        }
        push_path_arg(&mut args, "--chdir", &cwd);

        args.push("--clearenv".to_owned());
        for (name, value) in self.environment(env_home, &cwd, shell) {
            args.push("--setenv".to_owned());
            args.push(name);
            args.push(value);
        }

        args.push("--".to_owned());
        args.push(shell.to_owned());
        args.push("-c".to_owned());
        args.push(command.to_owned());

        let mut line = quote(&bwrap.to_string_lossy());
        for arg in args {
            line.push(' ');
            line.push_str(&quote(&arg));
        }
        Ok(line)
    }

    fn environment(&self, home: Option<&Path>, cwd: &Path, shell: &str) -> Vec<(String, String)> {
        let home = home
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "/tmp".to_owned());
        let path = std::env::var("PATH")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".to_owned());
        let term = std::env::var("TERM")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "xterm-256color".to_owned());
        let mut values: Vec<(String, String)> = vec![
            ("PATH".to_owned(), path),
            ("HOME".to_owned(), home),
            ("TMPDIR".to_owned(), "/tmp".to_owned()),
            ("TERM".to_owned(), term),
            ("SHELL".to_owned(), shell.to_owned()),
            ("PWD".to_owned(), cwd.display().to_string()),
        ];
        for name in OPTIONAL_ENV {
            if let Ok(value) = std::env::var(name) {
                if !value.is_empty() {
                    values.push(((*name).to_owned(), value));
                }
            }
        }

        for name in &self.env {
            if !is_safe_env_name(name) || values.iter().any(|(base, _)| base == name) {
                continue;
            }
            if let Ok(value) = std::env::var(name) {
                values.push((name.clone(), value));
            }
        }
        values
    }
}

/// Resolves the account home from passwd and `$HOME`; both are masked when
/// they differ so neither path exposes private files inside the sandbox.
fn resolved_homes() -> Vec<PathBuf> {
    let env_home = std::env::var_os("HOME").map(PathBuf::from);
    home_candidates(passwd_home(), env_home)
}

fn home_candidates(passwd: Option<PathBuf>, env: Option<PathBuf>) -> Vec<PathBuf> {
    let mut homes = Vec::new();
    for path in [passwd, env].into_iter().flatten() {
        let Some(path) = normalize_home(path) else {
            continue;
        };
        if !homes.contains(&path) {
            homes.push(path);
        }
    }
    homes
}

fn normalize_home(path: PathBuf) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let path = std::fs::canonicalize(&path).ok()?;
    (path != Path::new("/")).then_some(path)
}

#[cfg(unix)]
fn passwd_home() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;

    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1024 * 1024 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let pwd = unsafe { pwd.assume_init() };
        if pwd.pw_dir.is_null() {
            return None;
        }
        let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
        let path = PathBuf::from(OsStr::from_bytes(dir.to_bytes()));
        return (!path.as_os_str().is_empty()).then_some(path);
    }
}

#[cfg(not(unix))]
fn passwd_home() -> Option<PathBuf> {
    None
}

/// Finds `bwrap` on the process `PATH`.
pub fn find_bwrap() -> Option<PathBuf> {
    find_bwrap_in(std::env::var_os("PATH").as_deref())
}

/// Testable variant of [`find_bwrap`] that searches an explicit `PATH` value.
/// Only root-owned, non-group/world-writable executables are accepted: a
/// user-writable `bwrap` would let a sandboxed command replace the launcher and
/// escape the sandbox.
pub fn find_bwrap_in(path: Option<&OsStr>) -> Option<PathBuf> {
    find_executable_in(BWRAP_BINARY, path, true)
}

fn find_executable_in(name: &str, path: Option<&OsStr>, trusted: bool) -> Option<PathBuf> {
    let path = path?;
    std::env::split_paths(path).find_map(|dir| {
        // A relative PATH entry resolves against the caller's directory and can
        // point at an attacker-controlled shim. Only absolute entries are
        // trusted for the sandbox binary and the inner shell.
        if !dir.is_absolute() {
            return None;
        }
        let candidate = dir.join(name);
        let usable = if trusted {
            is_trusted_executable(&candidate)
        } else {
            is_executable(&candidate)
        };
        usable.then_some(candidate)
    })
}

/// Resolves a bare shell name so Bubblewrap does not depend on the cleared
/// environment to find the inner shell. The shell runs inside the sandbox, so
/// the stricter launcher ownership check is not required here.
fn resolve_program(name: &str) -> String {
    let resolved = if name.contains('/') {
        PathBuf::from(name)
    } else {
        find_executable_in(name, std::env::var_os("PATH").as_deref(), false)
            .unwrap_or_else(|| PathBuf::from(name))
    };
    // Canonicalize so a shell reached through a symlink (for example a Nix
    // profile under `$HOME`) resolves to its real, visible location instead of
    // being hidden by the home tmpfs.
    std::fs::canonicalize(&resolved)
        .unwrap_or(resolved)
        .display()
        .to_string()
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn is_trusted_executable(path: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    std::fs::metadata(path)
        .map(|metadata| {
            let mode = metadata.permissions().mode();
            metadata.is_file() && mode & 0o111 != 0 && metadata.uid() == 0 && mode & 0o022 == 0
        })
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_trusted_executable(_path: &Path) -> bool {
    false
}

/// Whether a configured environment variable may be passed into the sandbox.
/// The name must be a normal shell identifier and must not look like a secret
/// or a shell/loader startup hook.
pub fn is_safe_env_name(name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    let mut chars = name.chars();
    if !chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    if BASE_ENV.contains(&upper.as_str()) || DANGEROUS_ENV.contains(&upper.as_str()) {
        return false;
    }
    if upper == "KEY" || upper.ends_with("_KEY") || upper.ends_with("_PAT") {
        return false;
    }
    !SECRET_ENV_MARKERS
        .iter()
        .any(|marker| upper.contains(marker))
}

/// Rejects workspaces that cannot be both the approved writable directory and
/// safely masked runtime state. A workspace below `/dev`, `/proc`, or `/sys`
/// cannot be recreated inside the sandbox, and a workspace equal to a masked
/// runtime path would be hidden by its own mask.
fn validate_workspace(cwd: &Path) -> Result<(), SandboxError> {
    for path in ["/dev", "/proc", "/sys"] {
        if cwd.starts_with(path) {
            return Err(SandboxError::UnsupportedWorkspace(format!(
                "the workspace {} is inside {path}, which the sandbox does not recreate",
                cwd.display()
            )));
        }
    }
    for path in RUNTIME_PATHS {
        if cwd == Path::new(path) {
            return Err(SandboxError::UnsupportedWorkspace(format!(
                "the workspace {path} is a sandbox runtime path and cannot be approved as writable"
            )));
        }
    }
    Ok(())
}

fn push_sized_tmpfs(args: &mut Vec<String>, path: &Path) {
    args.push("--size".to_owned());
    args.push(TMPFS_SIZE_BYTES.to_string());
    push_path_arg(args, "--tmpfs", path);
}

fn push_runtime_masks(args: &mut Vec<String>) {
    push_sized_tmpfs(args, Path::new("/tmp"));
    push_sized_tmpfs(args, Path::new("/run"));
    if is_real_dir(Path::new("/var/run")) {
        push_sized_tmpfs(args, Path::new("/var/run"));
    }
    args.push("--dev".to_owned());
    args.push("/dev".to_owned());
    // `--dev` creates a default-sized, user-writable tmpfs: lock it down so a
    // sandboxed command cannot fill host RAM directly under /dev.
    args.push("--chmod".to_owned());
    args.push("0555".to_owned());
    args.push("/dev".to_owned());
    // `--dev` mounts a default-sized tmpfs; bound its shared-memory mount so a
    // sandboxed command cannot fill host RAM through `/dev/shm`.
    push_sized_tmpfs(args, Path::new("/dev/shm"));
    args.push("--proc".to_owned());
    args.push("/proc".to_owned());
}

/// Re-applies the runtime masks that the writable workspace bind covered.
/// `/var/run` is usually a symlink to `/run` and follows that mask, so it is
/// only re-mounted when the host has a real directory.
fn push_exposed_runtime_masks(args: &mut Vec<String>, cwd: &Path) {
    for path in RUNTIME_PATHS {
        let path = Path::new(path);
        if path.starts_with(cwd)
            && cwd != path
            && (path != Path::new("/var/run") || is_real_dir(path))
        {
            push_sized_tmpfs(args, path);
        }
    }
    for (path, flag) in [("/dev", "--dev"), ("/proc", "--proc")] {
        let path = Path::new(path);
        if path.starts_with(cwd) && cwd != path {
            args.push(flag.to_owned());
            args.push(path.display().to_string());
            if flag == "--dev" {
                // Re-bound `--dev` also reset the bounded `/dev/shm` mount and
                // the read-only mode, so re-apply both.
                args.push("--chmod".to_owned());
                args.push("0555".to_owned());
                args.push("/dev".to_owned());
                push_sized_tmpfs(args, Path::new("/dev/shm"));
            }
        }
    }
    // `/sys` is read-only through the base bind; re-assert that when a
    // writable root workspace would cover it.
    let sys = Path::new("/sys");
    if sys.exists() && sys.starts_with(cwd) && cwd != sys {
        push_path_arg(args, "--ro-bind", sys);
        args.push(sys.display().to_string());
    }
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn add_missing_dirs(
    args: &mut Vec<String>,
    created: &mut HashSet<PathBuf>,
    root: &Path,
    cwd: &Path,
) {
    let Ok(relative) = cwd.strip_prefix(root) else {
        return;
    };
    let mut current = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                current.push(part);
                if created.insert(current.clone()) {
                    push_path_arg(args, "--dir", &current);
                }
            }
            Component::CurDir => {}
            // Canonicalized workspace paths do not contain these; refusing to
            // guess keeps the mount setup from silently changing the target.
            _ => return,
        }
    }
}

fn push_path_arg(args: &mut Vec<String>, flag: &str, path: &Path) {
    args.push(flag.to_owned());
    args.push(path.display().to_string());
}

/// POSIX shell single-quoting. The result is safe to paste after `&&` in the
/// outer wrapper script.
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn config() -> SandboxConfig {
        SandboxConfig {
            required: true,
            network: false,
            env: Vec::new(),
        }
    }

    #[test]
    fn disabled_sandbox_leaves_the_command_unchanged() {
        let config = SandboxConfig::default();
        assert_eq!(config.status(), SandboxStatus::Disabled);
        assert_eq!(
            config.wrap("cargo test", Path::new("/repo"), "/bin/bash"),
            Ok("cargo test".to_owned())
        );
    }

    #[test]
    fn missing_bwrap_fails_closed() {
        let dir =
            std::env::temp_dir().join(format!("repterm-sandbox-empty-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(find_bwrap_in(Some(dir.as_os_str())), None);
        let error = config()
            .wrap_with_status(
                SandboxStatus::Unavailable("bubblewrap (bwrap) was not found on PATH".to_owned()),
                "cargo test",
                Path::new("/repo"),
                "/bin/bash",
            )
            .unwrap_err();
        assert!(error.to_string().contains("not found"), "{error}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wrap_binds_only_the_workspace_writable_and_blocks_network() {
        let wrapped = config()
            .wrap_with(
                Path::new("/usr/bin/bwrap"),
                "cargo test",
                Path::new("/repo/project"),
                "/bin/bash",
            )
            .unwrap();
        assert!(wrapped.contains("'--ro-bind' '/' '/'"), "{wrapped}");
        assert!(
            wrapped.contains("'--bind' '/repo/project' '/repo/project'"),
            "{wrapped}"
        );
        assert!(wrapped.contains("'--unshare-all'"), "{wrapped}");
        assert!(wrapped.contains("'--unshare-user'"), "{wrapped}");
        assert!(wrapped.contains("'--disable-userns'"), "{wrapped}");
        assert!(!wrapped.contains("'--share-net'"), "{wrapped}");
        assert!(wrapped.contains("'--die-with-parent'"), "{wrapped}");
        assert!(wrapped.contains("'--new-session'"), "{wrapped}");
        assert!(wrapped.contains("'--tmpfs' '/run'"), "{wrapped}");
        assert!(
            wrapped.contains("'--size' '67108864' '--tmpfs' '/dev/shm'"),
            "{wrapped}"
        );
        assert!(
            wrapped.contains("'--size' '67108864' '--tmpfs' '/tmp'"),
            "{wrapped}"
        );
        assert!(wrapped.contains("'--clearenv'"), "{wrapped}");
        assert!(wrapped.contains("'--chdir' '/repo/project'"), "{wrapped}");
        let shell =
            std::fs::canonicalize("/bin/bash").unwrap_or_else(|_| PathBuf::from("/bin/bash"));
        assert!(
            wrapped.contains(&format!("'{}' '-c' 'cargo test'", shell.display())),
            "{wrapped}"
        );
    }

    #[test]
    fn workspace_bind_does_not_re_expose_masked_runtime_paths() {
        let wrapped = config()
            .wrap_with(
                Path::new("/usr/bin/bwrap"),
                "ls",
                Path::new("/"),
                "/bin/bash",
            )
            .unwrap();
        let bind = wrapped.find("'--bind' '/' '/'").expect("workspace bind");
        for flag in [
            "'--tmpfs' '/tmp'",
            "'--tmpfs' '/run'",
            "'--dev' '/dev'",
            "'--tmpfs' '/dev/shm'",
            "'--proc' '/proc'",
        ] {
            let mask = wrapped.rfind(flag).unwrap_or_else(|| panic!("{flag}"));
            assert!(
                mask > bind,
                "{flag} must follow the workspace bind: {wrapped}"
            );
        }
    }

    #[test]
    fn runtime_paths_cannot_be_the_workspace() {
        for path in [
            "/tmp",
            "/run",
            "/var/run",
            "/dev",
            "/dev/shm",
            "/proc",
            "/proc/self",
            "/sys",
            "/sys/kernel",
        ] {
            let error = config()
                .wrap_with(
                    Path::new("/usr/bin/bwrap"),
                    "ls",
                    Path::new(path),
                    "/bin/bash",
                )
                .unwrap_err();
            assert!(error.to_string().contains("workspace"), "{path}: {error}");
        }
    }

    #[test]
    fn network_can_be_allowed_explicitly() {
        let config = SandboxConfig {
            network: true,
            ..config()
        };
        let wrapped = config
            .wrap_with(
                Path::new("/usr/bin/bwrap"),
                "curl https://example.test",
                Path::new("/repo"),
                "/bin/bash",
            )
            .unwrap();
        assert!(wrapped.contains("'--share-net'"), "{wrapped}");
        // When `agent_sandbox_network` is on and resolv.conf lives under the
        // masked `/run`, the resolved file is bound back so DNS still works.
        if let Ok(resolv) = std::fs::canonicalize("/etc/resolv.conf") {
            if resolv.starts_with("/run") {
                let bind = format!("'--ro-bind' '{}' '{}'", resolv.display(), resolv.display());
                assert!(wrapped.contains(&bind), "{wrapped}");
            }
        }
        assert_eq!(
            SandboxStatus::Ready(PathBuf::from("/usr/bin/bwrap")).label(true),
            "bubblewrap (network allowed)"
        );
        assert_eq!(
            SandboxStatus::Ready(PathBuf::from("/usr/bin/bwrap")).label(false),
            "bubblewrap (network blocked)"
        );
    }

    #[test]
    fn command_is_quoted_so_single_quotes_cannot_escape() {
        let wrapped = config()
            .wrap_with(
                Path::new("/usr/bin/bwrap"),
                "git commit -m 'hello world'",
                Path::new("/repo"),
                "/bin/bash",
            )
            .unwrap();
        assert!(
            wrapped.contains("'git commit -m '\\''hello world'\\'''"),
            "{wrapped}"
        );
    }

    #[test]
    fn home_is_hidden_and_a_workspace_inside_home_is_recreated() {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .and_then(|path| std::fs::canonicalize(path).ok());
        let Some(home) = home else {
            return;
        };
        if home == Path::new("/") {
            return;
        }
        let cwd = home.join("project");
        let wrapped = config()
            .wrap_with(Path::new("/usr/bin/bwrap"), "ls", &cwd, "/bin/bash")
            .unwrap();
        // When HOME is under /tmp, the /tmp tmpfs below covers it.
        let hidden = if home.starts_with("/tmp") {
            wrapped.contains("'--tmpfs' '/tmp'")
        } else {
            wrapped.contains(&format!("'--tmpfs' '{}'", home.display()))
        };
        assert!(hidden, "{wrapped}");
        assert!(
            wrapped.contains(&format!("'--dir' '{}'", cwd.display())),
            "{wrapped}"
        );
        assert!(
            wrapped.contains(&format!("'--bind' '{}' '{}'", cwd.display(), cwd.display())),
            "{wrapped}"
        );
    }

    #[test]
    fn home_candidates_cover_passwd_home_when_home_is_unset_or_differs() {
        let base = std::env::temp_dir().join(format!(
            "repterm-sandbox-home-candidates-{}",
            std::process::id()
        ));
        let account = base.join("account");
        let decoy = base.join("decoy");
        fs::create_dir_all(&account).unwrap();
        fs::create_dir_all(&decoy).unwrap();
        let account = std::fs::canonicalize(account).unwrap();
        let decoy = std::fs::canonicalize(decoy).unwrap();

        assert_eq!(
            home_candidates(Some(account.clone()), None),
            vec![account.clone()]
        );
        let homes = home_candidates(Some(account.clone()), Some(decoy.clone()));
        assert_eq!(homes, vec![account, decoy]);
        assert!(home_candidates(None, Some(PathBuf::from("relative/home"))).is_empty());

        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn unsafe_environment_names_are_ignored() {
        for name in [
            "AWS_SECRET_ACCESS_KEY",
            "AWS_ACCESS_KEY_ID",
            "MYSQL_PWD",
            "GITHUB_TOKEN",
            "DATABASE_PASSWORD",
            "DB_PASS",
            "SSH_PASSPHRASE",
            "AWS_CREDS",
            "GITHUB_PAT",
            "SSH_AUTH_SOCK",
            "LD_PRELOAD",
            "BASH_ENV",
            "PATH",
            "HOME",
            "not a name",
            "1BAD",
        ] {
            assert!(!is_safe_env_name(name), "{name}");
        }
        for name in ["CARGO_HOME", "RUSTUP_HOME", "EDITOR", "NO_COLOR"] {
            assert!(is_safe_env_name(name), "{name}");
        }
    }
}
