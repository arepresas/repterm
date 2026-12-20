//! Library facade for headless tests.
//!
//! The desktop application is built from `src/main.rs`; integration tests link
//! this target to arrange real tabs, PTYs, and saved workspaces without
//! starting a display server, and to exercise the GUI-independent domain
//! modules re-exported from `repterm-core`.
//!
//! Pure domain modules and their unit tests live in `crates/repterm-core`, so
//! they compile once and can run with `cargo test -p repterm-core` without any
//! GUI dependencies. The remaining window/PTY modules stay in the binary
//! package; `persistence` and `tabs` are still exposed here when this target is
//! compiled as a dependency for integration tests.

pub use repterm_core::blocks;
pub use repterm_core::command_preview;
pub use repterm_core::diagnostics;
pub use repterm_core::exec;
pub use repterm_core::gitinfo;
pub use repterm_core::jobs;
pub use repterm_core::live_session;
pub use repterm_core::llm;
pub use repterm_core::manpages;
pub use repterm_core::notifications;
pub use repterm_core::recording;
pub use repterm_core::safe_fs;
pub use repterm_core::sandbox;
pub use repterm_core::shell;
pub use repterm_core::ssh;
pub use repterm_core::test_results;
pub use repterm_core::tools;

pub mod log_follow;
#[cfg(not(test))]
pub mod persistence;
/// Project environment detection, explicit loading, cancellation and redaction.
/// Exported so headless tests can exercise it without a window.
pub mod project_env;
#[cfg(not(test))]
pub mod tabs;
