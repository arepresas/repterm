//! Library surface for headless tests.
//!
//! The desktop application is still built from `src/main.rs`; integration tests
//! link this target to arrange real tabs, PTYs, and saved workspaces without
//! starting a display server, and to exercise the window-independent execute
//! policy and tool/LLM helpers (`tests/exec_policy.rs`, `tests/agent_policy.rs`)
//! directly. Unit tests stay in the binary target, so the remaining modules
//! are only compiled into the library when it is not the test harness; `exec`
//! stays available so its unit tests also run here.

#[cfg(not(test))]
pub mod blocks;
pub mod diagnostics;
pub mod exec;
#[cfg(not(test))]
pub mod notifications;
#[cfg(not(test))]
pub mod persistence;
/// Project environment detection, explicit loading, cancellation and redaction.
/// Exported so headless tests can exercise it without a window.
pub mod project_env;
pub mod sandbox;
#[cfg(not(test))]
pub mod shell;
/// SSH config parsing, command construction and the remote marker protocol.
/// Exported so headless tests can exercise them without a window.
pub mod ssh;
pub mod test_results;
// The GUI app reads the pane fields; the library only needs the public tab
// API, so `Pane` carries a targeted dead-code allow for its main-only fields.
#[cfg(not(test))]
pub mod tabs;
// Exported for the headless policy tests in `tests/agent_policy.rs`. The GUI
// binary uses these modules directly, so the library surface intentionally
// mirrors only the pieces that can be exercised without a window.
#[allow(dead_code)]
mod gitinfo;
#[allow(dead_code)]
pub mod llm;
pub mod log_follow;
mod safe_fs;
#[allow(dead_code)]
pub mod tools;
