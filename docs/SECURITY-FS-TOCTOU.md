# Filesystem approval TOCTOU hardening

This note covers issue #152: closing the time-of-check/time-of-use gap between
approving an agent filesystem operation and mutating the filesystem.

## Supported platforms and syscalls

The implementation lives in `crates/repterm-core/src/safe_fs.rs` and uses only the Rust standard
library plus the existing `libc` dependency (`cfg(unix)`). No new crates are
added.

| Platform | Mechanism | Behavior |
| --- | --- | --- |
| Linux 5.6+ | `openat2` with `RESOLVE_BENEATH \| RESOLVE_NO_SYMLINKS \| RESOLVE_NO_MAGICLINKS` | Preferred for opening directories beneath the anchor. |
| Older Linux kernels, macOS, and other Unix | Component-by-component `openat` with `O_NOFOLLOW \| O_DIRECTORY \| O_CLOEXEC` from an anchored directory descriptor | Safe fallback used when `openat2` returns `ENOSYS`, `EINVAL`, `EOPNOTSUPP`, or `EPERM`. |
| Windows and other non-Unix platforms | None | Fails closed: filesystem tools return an explicit unsupported error instead of using path-based I/O. |

The `openat2` fallback is deliberately limited to descriptor-relative no-follow
operations. It never falls back to `std::fs` path lookups or symlink-following
opens. Missing parent directories are created with `mkdirat` while walking
directory descriptors with `O_NOFOLLOW`; the final file is opened relative to
that parent descriptor with `O_NOFOLLOW`.

## Approval and execution flow

1. `classify_tool_with_path` resolves the requested path once and returns both
   the policy decision and the resolved path.
2. The turn/approval state stores that resolved path in `PermissionKey` and
   carries it through `ToolAction::Execute` as `approved_path`.
3. The app calls `execute_approved` with that bound path. Execution does not
   re-resolve the raw model-supplied path after the human decision.
4. `safe_fs` opens an anchor directory descriptor: the active tab directory
   (`cwd`) for targets inside it, or `/` for explicitly approved outside paths.
   The target is then traversed and opened relative to that descriptor with
   no-follow semantics.
5. Immediately before reading or mutating a file, the opened descriptor is
   checked to be a regular file with a link count of one on Unix. Directory
   listings open the target directory with the same no-follow traversal and
   inspect entries with `fstatat(..., AT_SYMLINK_NOFOLLOW)`. Sensitive path
   checks are re-run on both the raw and resolved paths. Writes create and
   fill a temporary file relative to the retained parent descriptor (with the
   target's permissions from creation) and replace the final component with
   `renameat`; the target is never reopened by path.

The existing policy behavior is unchanged: sensitive paths remain always-denied,
`.git` writes and reads still need fresh approval, writes still always show a
diff card, and session grants/fresh-approval rules keep their current scope.
Direct callers of `execute` without a bound approved path fail closed if a
lexically in-tab path resolves outside the tab through a symlink.

## Fallback behavior

- `openat2` errors other than kernel/ABI unavailability (for example `ELOOP`,
  `ENOENT`, or `EACCES`) are returned as failures; they do not trigger the
  fallback.
- The `openat` walk rejects symlink components on every step because each
  component is opened with `O_NOFOLLOW` and `O_DIRECTORY`. A symlink swapped in
  after approval therefore returns an error instead of retargeting the write.
- Non-Unix builds compile the same tool API and return
  `ErrorKind::Unsupported` with an explanation that descriptor-anchored
  no-follow operations are unavailable.

## Residual risks

- A same-user process with write access to the directory tree can still rename
  or replace a directory with another real directory at the same path. The
  descriptor anchors each operation to the inode/path opened at execution time;
  the symlink-redirection and dangling-link races are closed, but same-user
  filesystem races over real directories are outside this change.
- Writes replace the target using a synced temporary file plus `renameat`.
  A crash before the rename can leave a stale hidden temporary file, but the
  original target is not truncated.
- Link-count validation happens immediately before mutation on the opened
  descriptor, but a same-user process can create a hard link after that check.
  The policy still rejects any regular file with more than one hard link.
- A process that can already read the same files with the same user privileges
  can still observe their contents; this hardening protects against path
  substitution between approval and I/O, not against a compromised same-user
  account.

## Measured results

Tested on Linux 7.0.0-1018-aws (x86_64):

- `tests/agent_policy.rs` deterministic race harness passes:
  - swapping an approved parent directory for a symlink outside the tab makes
    bound-path execution fail and leaves the outside target absent;
  - swapping the final file for a dangling symlink to an outside path leaves the
    outside target absent;
  - swapping a read target for an outside symlink does not return outside
    contents;
  - an approval bound to the resolved path still fails closed after the parent
    swap, while a legitimately approved outside path still writes its approved
    target.
- `safe_fs` unit tests cover the `openat2` path and directly exercise the
  `openat` component-walk fallback, including symlink rejection and safe
  `mkdirat` parent creation.
- `cargo deny check` and `cargo audit` pass with the existing lockfile; no
  dependency changes are introduced by this hardening.
