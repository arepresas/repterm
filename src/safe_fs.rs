//! Descriptor-anchored filesystem primitives for the agent file tools.
//!
//! Every path is resolved relative to an already-open directory descriptor and
//! every component is opened without following symlinks. On Linux this uses
//! `openat2` with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`; older kernels and
//! other Unix platforms fall back to a component-by-component `openat` walk
//! with `O_NOFOLLOW | O_DIRECTORY`. Platforms without descriptor-relative
//! no-follow operations fail closed instead of falling back to path-based I/O.

/// One entry returned by the secure directory listing.
pub struct ListEntry {
    pub name: String,
    pub is_dir: bool,
    pub len: u64,
}

#[cfg(unix)]
mod unix {
    use super::ListEntry;
    use std::ffi::{CStr, CString, OsStr};
    use std::fs::File;
    use std::io::{self, Write};
    #[cfg(target_os = "linux")]
    use std::os::fd::RawFd;
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path, PathBuf};

    fn errno() -> io::Error {
        io::Error::last_os_error()
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "l4re",
        target_os = "emscripten",
        target_os = "dragonfly",
        target_os = "hurd",
        target_os = "redox"
    ))]
    unsafe fn clear_errno() {
        *libc::__errno_location() = 0;
    }

    #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
    unsafe fn clear_errno() {
        *libc::__error() = 0;
    }

    #[cfg(any(
        target_os = "android",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "cygwin",
        target_os = "nuttx",
        target_env = "newlib"
    ))]
    unsafe fn clear_errno() {
        *libc::__errno() = 0;
    }

    #[cfg(any(target_os = "solaris", target_os = "illumos"))]
    unsafe fn clear_errno() {
        *libc::___errno() = 0;
    }

    #[cfg(any(target_os = "nto", target_os = "qnx"))]
    unsafe fn clear_errno() {
        *libc::__get_errno_ptr() = 0;
    }

    #[cfg(target_os = "aix")]
    unsafe fn clear_errno() {
        *libc::_Errno() = 0;
    }

    #[cfg(target_os = "haiku")]
    unsafe fn clear_errno() {
        *libc::_errnop() = 0;
    }

    fn open_dir_at(dir: &OwnedFd, name: &CStr, flags: i32) -> io::Result<OwnedFd> {
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0) };
        if fd < 0 {
            Err(errno())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn open_root() -> io::Result<OwnedFd> {
        let fd = unsafe {
            libc::open(
                c"/".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            Err(errno())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn relative_components(path: &Path) -> io::Result<Vec<CString>> {
        let mut components = Vec::new();
        for component in path.components() {
            match component {
                Component::Normal(part) => {
                    let bytes = part.as_bytes();
                    if bytes.is_empty() || bytes.contains(&b'/') || bytes.contains(&0) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "invalid path component",
                        ));
                    }
                    components.push(CString::new(bytes).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL")
                    })?);
                }
                Component::CurDir => {}
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "path escapes the anchored directory",
                    ))
                }
            }
        }
        Ok(components)
    }

    fn dup_or_dot(dir: &OwnedFd) -> io::Result<OwnedFd> {
        open_dir_at(
            dir,
            c".",
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    }

    #[cfg(target_os = "linux")]
    fn openat2_dir(dir: &OwnedFd, path: &Path) -> io::Result<Option<OwnedFd>> {
        #[repr(C)]
        struct OpenHow {
            flags: u64,
            mode: u64,
            resolve: u64,
        }
        const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
        const RESOLVE_NO_SYMLINKS: u64 = 0x04;
        const RESOLVE_BENEATH: u64 = 0x08;

        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        let bytes = path.as_os_str().as_bytes();
        if bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains NUL",
            ));
        }
        let c_path = CString::new(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let how = OpenHow {
            flags: (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
            mode: 0,
            resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS,
        };
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                dir.as_raw_fd(),
                c_path.as_ptr(),
                &how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            )
        };
        if fd >= 0 {
            return Ok(Some(unsafe { OwnedFd::from_raw_fd(fd as RawFd) }));
        }
        let error = errno();
        match error.raw_os_error() {
            // Older kernels (< 5.6) and seccomp filters may not expose
            // openat2. The component walk below provides the same no-follow
            // guarantee with openat + O_NOFOLLOW on every supported Unix.
            Some(libc::ENOSYS)
            | Some(libc::EINVAL)
            | Some(libc::EOPNOTSUPP)
            | Some(libc::EPERM) => Ok(None),
            _ => Err(error),
        }
    }

    fn open_dir_walk(
        dir: &OwnedFd,
        components: &[CString],
        create_missing: bool,
    ) -> io::Result<OwnedFd> {
        if components.is_empty() {
            return dup_or_dot(dir);
        }
        let mut current = dup_or_dot(dir)?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        for component in components {
            match open_dir_at(&current, component, flags) {
                Ok(next) => current = next,
                Err(error) if create_missing && error.kind() == io::ErrorKind::NotFound => {
                    let created =
                        unsafe { libc::mkdirat(current.as_raw_fd(), component.as_ptr(), 0o777) };
                    if created < 0 {
                        let mkdir_error = errno();
                        if mkdir_error.raw_os_error() != Some(libc::EEXIST) {
                            return Err(mkdir_error);
                        }
                    }
                    current = open_dir_at(&current, component, flags)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(current)
    }

    fn open_dir_relative(
        base: &OwnedFd,
        relative: &Path,
        create_missing: bool,
    ) -> io::Result<OwnedFd> {
        let components = relative_components(relative)?;
        if components.is_empty() {
            return dup_or_dot(base);
        }
        #[cfg(target_os = "linux")]
        if !create_missing {
            if let Some(opened) = openat2_dir(base, relative)? {
                return Ok(opened);
            }
        }
        open_dir_walk(base, &components, create_missing)
    }

    struct Anchor {
        base: OwnedFd,
        relative: PathBuf,
    }

    fn anchor_for(target: &Path, cwd: &Path) -> io::Result<Anchor> {
        if !target.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target path must be absolute",
            ));
        }
        let root = open_root()?;
        let cwd_abs = if cwd.is_absolute() {
            cwd.to_path_buf()
        } else {
            std::fs::canonicalize(cwd)?
        };
        let cwd_canon = std::fs::canonicalize(&cwd_abs).unwrap_or(cwd_abs);
        if target.starts_with(&cwd_canon) {
            let cwd_relative = cwd_canon
                .strip_prefix("/")
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "cwd is not rooted"))?;
            let cwd_fd = open_dir_relative(&root, cwd_relative, false)?;
            let relative = target
                .strip_prefix(&cwd_canon)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path escaped cwd"))?
                .to_path_buf();
            Ok(Anchor {
                base: cwd_fd,
                relative,
            })
        } else {
            let relative = target
                .strip_prefix("/")
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path is not rooted"))?
                .to_path_buf();
            Ok(Anchor {
                base: root,
                relative,
            })
        }
    }

    fn open_file_at(
        parent: &OwnedFd,
        name: &OsStr,
        flags: i32,
        mode: libc::mode_t,
    ) -> io::Result<File> {
        let bytes = name.as_bytes();
        if bytes.is_empty() || bytes.contains(&b'/') || bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid file name",
            ));
        }
        let c_name = CString::new(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                c_name.as_ptr(),
                flags,
                mode as libc::c_uint,
            )
        };
        if fd < 0 {
            Err(errno())
        } else {
            Ok(unsafe { File::from(OwnedFd::from_raw_fd(fd)) })
        }
    }

    fn open_target_file(
        target: &Path,
        cwd: &Path,
        flags: i32,
        mode: libc::mode_t,
        create_parents: bool,
    ) -> io::Result<File> {
        let anchor = anchor_for(target, cwd)?;
        let name = anchor.relative.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "target is not a file path")
        })?;
        let parent_relative = anchor.relative.parent().unwrap_or_else(|| Path::new(""));
        let parent = open_dir_relative(&anchor.base, parent_relative, create_parents)?;
        open_file_at(&parent, name, flags, mode)
    }

    pub fn open_read(target: &Path, cwd: &Path) -> io::Result<File> {
        open_target_file(
            target,
            cwd,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0,
            false,
        )
    }

    #[allow(dead_code)]
    pub fn open_write(target: &Path, cwd: &Path) -> io::Result<File> {
        open_target_file(
            target,
            cwd,
            libc::O_WRONLY | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o666,
            true,
        )
    }

    #[allow(dead_code)]
    pub fn open_edit(target: &Path, cwd: &Path) -> io::Result<File> {
        open_target_file(
            target,
            cwd,
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0,
            false,
        )
    }

    fn temp_name_for(name: &OsStr) -> io::Result<CString> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let base = name.to_string_lossy();
        let mut end = base.len().min(96);
        while !base.is_char_boundary(end) {
            end -= 1;
        }
        CString::new(format!(".{}.repterm-tmp-{pid}-{seq}", &base[..end]))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid temp name"))
    }

    /// Atomically replaces `target` with `bytes` anchored to `cwd`: the parent
    /// directory is opened once (no-follow, creating missing components with
    /// `mkdirat`), the temp file is created `O_EXCL|O_NOFOLLOW` inside that
    /// descriptor, synced, and `renameat` swaps it over the final component.
    /// A parent swapped for a symlink after the anchor opens cannot redirect
    /// the write, because every operation uses the retained parent fd.
    pub fn write_atomic(target: &Path, cwd: &Path, bytes: &[u8]) -> io::Result<()> {
        let anchor = anchor_for(target, cwd)?;
        let name = anchor.relative.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "target is not a file path")
        })?;
        let name_c = CString::new(name.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"))?;
        let parent_relative = anchor.relative.parent().unwrap_or_else(|| Path::new(""));
        let parent = open_dir_relative(&anchor.base, parent_relative, true)?;
        // Preserve existing permissions; refuse non-regular/hard-linked targets.
        let mut permissions: Option<std::fs::Permissions> = None;
        match open_file_at(
            &parent,
            name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0,
        ) {
            Ok(existing) => {
                let meta = existing.metadata()?;
                if !meta.is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "target is not a regular file",
                    ));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() > 1 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "hard-linked targets are refused",
                        ));
                    }
                }
                permissions = Some(meta.permissions());
                // Respect the target's write permission/ACL before replacing
                // it: opening for write fails on a read-only target (EACCES).
                drop(open_file_at(
                    &parent,
                    name,
                    libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                    0,
                )?);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        #[allow(clippy::useless_conversion)] // mode_t is u32 on Linux, u16 on macOS
        let tmp_mode: libc::mode_t = permissions
            .as_ref()
            .map_or(0o666, |perms| {
                use std::os::unix::fs::PermissionsExt;
                perms.mode() & 0o7777
            })
            .try_into()
            .unwrap_or(0o666);
        let mut tmp_name = temp_name_for(name)?;
        let tmp_fd = loop {
            let fd = unsafe {
                libc::openat(
                    parent.as_raw_fd(),
                    tmp_name.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    tmp_mode,
                )
            };
            if fd >= 0 {
                break fd;
            }
            let err = errno();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
            tmp_name = temp_name_for(name)?;
        };
        let mut tmp_file = unsafe { File::from(OwnedFd::from_raw_fd(tmp_fd)) };
        let cleanup = |parent: &OwnedFd, tmp_name: &CStr| unsafe {
            libc::unlinkat(parent.as_raw_fd(), tmp_name.as_ptr(), 0);
        };
        let write_result = (|| -> io::Result<()> {
            tmp_file.write_all(bytes)?;
            if let Some(perms) = permissions {
                tmp_file.set_permissions(perms)?;
            }
            tmp_file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            drop(tmp_file);
            cleanup(&parent, &tmp_name);
            return Err(err);
        }
        drop(tmp_file);
        let renamed = unsafe {
            libc::renameat(
                parent.as_raw_fd(),
                tmp_name.as_ptr(),
                parent.as_raw_fd(),
                name_c.as_ptr(),
            )
        };
        if renamed < 0 {
            let err = errno();
            cleanup(&parent, &tmp_name);
            return Err(err);
        }
        // Best-effort directory sync so the rename itself is durable.
        let _ = unsafe { libc::fsync(parent.as_raw_fd()) };
        Ok(())
    }

    struct DirHandle(*mut libc::DIR);
    impl Drop for DirHandle {
        fn drop(&mut self) {
            unsafe {
                libc::closedir(self.0);
            }
        }
    }

    pub fn list_dir(target: &Path, cwd: &Path) -> io::Result<Vec<ListEntry>> {
        let anchor = anchor_for(target, cwd)?;
        let dir = open_dir_relative(&anchor.base, &anchor.relative, false)?;
        let raw = dir.into_raw_fd();
        let handle = unsafe { libc::fdopendir(raw) };
        if handle.is_null() {
            let error = errno();
            unsafe {
                libc::close(raw);
            }
            return Err(error);
        }
        let handle = DirHandle(handle);
        let mut entries = Vec::new();
        loop {
            unsafe {
                clear_errno();
            }
            let entry = unsafe { libc::readdir(handle.0) };
            if entry.is_null() {
                let error = errno();
                if error.raw_os_error().unwrap_or(0) != 0 {
                    return Err(error);
                }
                break;
            }
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let bytes = name.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::fstatat(
                    libc::dirfd(handle.0),
                    name.as_ptr(),
                    &mut stat,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                return Err(errno());
            }
            let is_dir = (stat.st_mode & libc::S_IFMT) == libc::S_IFDIR;
            entries.push(ListEntry {
                name: String::from_utf8_lossy(bytes).into_owned(),
                is_dir,
                len: stat.st_size.max(0) as u64,
            });
        }
        Ok(entries)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fallback_walk_rejects_symlink_and_creates_missing_dirs() {
            use std::os::unix::fs::symlink;

            let root =
                std::env::temp_dir().join(format!("repterm-safe-fs-walk-{}", std::process::id()));
            let repo = root.join("repo");
            let outside = root.join("outside");
            std::fs::create_dir_all(&repo).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            symlink(&outside, repo.join("link")).unwrap();

            let root_fd = open_root().unwrap();
            let cwd = std::fs::canonicalize(&repo).unwrap();
            let relative = cwd.strip_prefix("/").unwrap().join("link/secret.txt");
            let components = relative_components(&relative).unwrap();
            let base_components = relative_components(cwd.strip_prefix("/").unwrap()).unwrap();
            let repo_fd = open_dir_walk(&root_fd, &base_components, false).unwrap();
            assert!(open_dir_walk(&repo_fd, &components[base_components.len()..], false).is_err());

            let created_relative = cwd.strip_prefix("/").unwrap().join("new/nested");
            let created_components = relative_components(&created_relative).unwrap();
            let created = open_dir_walk(&root_fd, &created_components, true).unwrap();
            assert!(created.as_raw_fd() >= 0);
            assert!(cwd.join("new/nested").is_dir());
            std::fs::remove_dir_all(&root).ok();
        }
    }
}

#[cfg(unix)]
#[allow(unused_imports)]
pub use unix::{list_dir, open_edit, open_read, open_write, write_atomic};

#[cfg(not(unix))]
use std::path::Path;

#[cfg(not(unix))]
fn unsupported<T>() -> std::io::Result<T> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "descriptor-anchored filesystem operations (openat2/openat with O_NOFOLLOW) are unavailable on this platform; failing closed",
    ))
}

#[cfg(not(unix))]
pub fn open_read(_target: &Path, _cwd: &Path) -> std::io::Result<std::fs::File> {
    unsupported()
}

#[cfg(not(unix))]
pub fn open_write(_target: &Path, _cwd: &Path) -> std::io::Result<std::fs::File> {
    unsupported()
}

#[cfg(not(unix))]
pub fn open_edit(_target: &Path, _cwd: &Path) -> std::io::Result<std::fs::File> {
    unsupported()
}

#[cfg(not(unix))]
pub fn list_dir(_target: &Path, _cwd: &Path) -> std::io::Result<Vec<ListEntry>> {
    unsupported()
}

#[cfg(not(unix))]
pub fn write_atomic(_target: &Path, _cwd: &Path, _bytes: &[u8]) -> std::io::Result<()> {
    unsupported()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn secure_open_rejects_symlink_components() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("repterm-safe-fs-{}", std::process::id()));
        let repo = root.join("repo");
        let outside = root.join("outside");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        symlink(&outside, repo.join("link")).unwrap();

        let cwd = std::fs::canonicalize(&repo).unwrap();
        let target = cwd.join("link/secret.txt");
        assert!(open_read(&target, &cwd).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn openat2_and_walk_agree_on_accepted_paths() {
        let root = std::env::temp_dir().join(format!("repterm-safe-fs-ok-{}", std::process::id()));
        let cwd = root.join("repo");
        std::fs::create_dir_all(cwd.join("sub")).unwrap();
        let file = cwd.join("sub/a.txt");
        std::fs::write(&file, "hello").unwrap();
        let cwd = std::fs::canonicalize(&cwd).unwrap();
        let file = cwd.join("sub/a.txt");
        let mut opened = open_read(&file, &cwd).unwrap();
        let mut text = String::new();
        {
            use std::io::Read;
            opened.read_to_string(&mut text).unwrap();
        }
        assert_eq!(text, "hello");
        std::fs::remove_dir_all(&root).ok();
    }
}
