//! Library surface for headless tests.
//!
//! The desktop application is still built from `src/main.rs`; this target
//! exposes the window-independent execute policy and tool/LLM helpers so
//! integration tests such as `tests/exec_policy.rs` and
//! `tests/agent_policy.rs` can exercise them directly.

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
