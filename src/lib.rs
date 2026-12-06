//! Library surface for headless tests.
//!
//! The desktop application is still built from `src/main.rs`; this target only
//! exposes the modules that are useful without a window so integration tests
//! such as `tests/exec_policy.rs` can exercise them directly.

pub mod exec;
pub mod exec_policy;
pub mod gitinfo;
pub mod notifications;
pub mod settings;
pub mod tools;

pub use exec::{
    audit, audit_path, deny_reason, evaluate, permission_path, risk, ExecDecision, ExecPolicy,
    ExecRisk, DEFAULT_EXEC_ALLOWLIST,
};
