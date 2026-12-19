use std::collections::HashMap;
use std::path::PathBuf;

const DEFAULT_SHELL: &str = "/bin/bash";

#[derive(Debug, Clone)]
pub struct BackendSettings {
    pub shell: String,
    pub args: Vec<String>,
    pub working_directory: Option<PathBuf>,
    /// Extra environment variables passed to the spawned PTY shell. Used by
    /// repterm to start a tab inside an explicitly loaded project environment.
    pub env: HashMap<String, String>,
    /// Opt-in Kitty graphics protocol support. Disabled by default.
    pub images_enabled: bool,
}

impl Default for BackendSettings {
    fn default() -> Self {
        Self {
            shell: DEFAULT_SHELL.to_string(),
            args: vec![],
            working_directory: None,
            env: HashMap::new(),
            images_enabled: false,
        }
    }
}
