//! Library surface for headless tests.
//!
//! The desktop application is still built from `src/main.rs`; integration tests
//! link this target to arrange real tabs, PTYs, and saved workspaces without
//! starting a display server. Unit tests stay in the binary target, so the
//! remaining modules are only compiled into the library when it is not the
//! test harness; `exec` stays available so its unit tests also run here.

#[cfg(not(test))]
pub mod blocks;
pub mod exec;
#[cfg(not(test))]
pub mod notifications;
#[cfg(not(test))]
pub mod persistence;
#[cfg(not(test))]
pub mod shell;
// The GUI app reads these pane fields; the library only needs the public tab
// API, so silence dead-code warnings for fields whose consumers live in main.
#[cfg(not(test))]
#[allow(dead_code)]
pub mod tabs;
