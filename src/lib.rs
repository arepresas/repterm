//! Library surface for headless tests.
//!
//! The desktop application is still built from `src/main.rs`; this target only
//! exposes the window-independent execute policy so integration tests such as
//! `tests/exec_policy.rs` can exercise it directly.

pub mod blocks;
pub mod exec;
