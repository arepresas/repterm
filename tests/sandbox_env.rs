//! Sandbox environment and home-resolution acceptance checks.
//!
//! This lives in its own test binary because it mutates the process-wide
//! environment. Keeping it isolated avoids racing the other sandbox tests that
//! read `PATH`/`HOME` in parallel, following the `agent_audit.rs` pattern.

use repterm::sandbox::SandboxConfig;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn required() -> SandboxConfig {
    SandboxConfig {
        required: true,
        network: false,
        env: Vec::new(),
    }
}

fn masked(wrapped: &str, home: &Path) -> bool {
    if home == Path::new("/tmp") || home.starts_with("/tmp") {
        wrapped.contains("'--tmpfs' '/tmp'")
    } else {
        wrapped.contains(&format!("'--tmpfs' '{}'", home.display()))
    }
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
        return Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())));
    }
}

#[cfg(not(unix))]
fn passwd_home() -> Option<PathBuf> {
    None
}

#[test]
fn configured_safe_environment_is_passed_through() {
    let _guard = ENV_LOCK.lock().unwrap();
    std::env::set_var("REPTERM_TEST_SANDBOX_ENV", "visible");
    let config = SandboxConfig {
        required: true,
        network: false,
        env: vec![
            "REPTERM_TEST_SANDBOX_ENV".to_owned(),
            "AWS_SECRET_KEY".to_owned(),
        ],
    };
    let wrapped = config
        .wrap_with(
            Path::new("/usr/bin/bwrap"),
            "env",
            Path::new("/repo"),
            "/bin/bash",
        )
        .unwrap();
    assert!(
        wrapped.contains("'REPTERM_TEST_SANDBOX_ENV' 'visible'"),
        "{wrapped}"
    );
    assert!(!wrapped.contains("AWS_SECRET_KEY"), "{wrapped}");
    std::env::remove_var("REPTERM_TEST_SANDBOX_ENV");
}

#[test]
fn passwd_home_is_masked_when_home_is_unset_or_mismatched() {
    let _guard = ENV_LOCK.lock().unwrap();
    let Some(passwd_home) = passwd_home() else {
        return;
    };
    let Ok(account_home) = std::fs::canonicalize(passwd_home) else {
        return;
    };
    if account_home == Path::new("/") {
        return;
    }
    let previous = std::env::var_os("HOME");

    std::env::remove_var("HOME");
    let wrapped = required()
        .wrap_with(
            Path::new("/usr/bin/bwrap"),
            "ls",
            Path::new("/workspace/repo"),
            "/bin/bash",
        )
        .unwrap();
    assert!(masked(&wrapped, &account_home), "{wrapped}");

    let decoy =
        std::env::temp_dir().join(format!("repterm-sandbox-decoy-home-{}", std::process::id()));
    std::fs::create_dir_all(&decoy).unwrap();
    let decoy = std::fs::canonicalize(&decoy).unwrap();
    std::env::set_var("HOME", &decoy);
    let wrapped = required()
        .wrap_with(
            Path::new("/usr/bin/bwrap"),
            "ls",
            Path::new("/workspace/repo"),
            "/bin/bash",
        )
        .unwrap();
    assert!(masked(&wrapped, &account_home), "{wrapped}");
    assert!(masked(&wrapped, &decoy), "{wrapped}");

    match previous {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    std::fs::remove_dir_all(&decoy).ok();
}
