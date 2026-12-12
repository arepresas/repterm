//! Library surface for headless tests.
//!
//! The desktop application is still built from `src/main.rs`; this target only
//! exposes the window-independent execute policy so integration tests such as
//! `tests/exec_policy.rs` can exercise it directly.

pub mod exec;
// Exported for the headless policy tests in `tests/agent_policy.rs`. The GUI
// binary uses these modules directly, so the library surface intentionally
// mirrors only the pieces that can be exercised without a window.
#[allow(dead_code)]
mod gitinfo;
#[allow(dead_code)]
pub mod llm;
#[allow(dead_code)]
pub mod tools;
