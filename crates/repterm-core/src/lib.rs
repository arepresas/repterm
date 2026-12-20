//! GUI-independent domain logic for repterm.
//!
//! This crate holds pure models, parsers, policies, and helpers that do not
//! depend on egui, eframe, or a display server. The `repterm` package keeps the
//! desktop UI, PTY/tab integration, and binary entry points and re-exports the
//! modules below so existing headless integration tests keep working.

pub mod blocks;
pub mod command_preview;
pub mod diagnostics;
pub mod exec;
pub mod gitinfo;
pub mod jobs;
pub mod live_session;
pub mod llm;
pub mod manpages;
pub mod notifications;
pub mod recording;
pub mod safe_fs;
pub mod sandbox;
pub mod shell;
pub mod ssh;
pub mod test_results;
pub mod tools;
