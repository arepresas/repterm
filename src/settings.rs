use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

const DEFAULT_BASE_URL: &str = "http://localhost:4000/v1";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CursorStyle {
    #[default]
    Block,
    Beam,
    Underline,
}

impl CursorStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::Block => "Block",
            Self::Beam => "Beam",
            Self::Underline => "Underline",
        }
    }

    pub fn all() -> [Self; 3] {
        [Self::Block, Self::Beam, Self::Underline]
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub include_terminal_context: bool,
    pub send_session_id: bool,
    pub selection_requires_shift: bool,
    pub show_footer: bool,
    pub notify_threshold_secs: Option<u64>,
    pub focus_on_notification_click: bool,
    pub theme: String,
    pub font_family: String,
    pub font_size: f32,
    pub ligatures: bool,
    pub line_height: f32,
    pub opacity: f32,
    pub cursor_style: CursorStyle,
    pub cursor_blink: bool,
    pub links_enabled: bool,
    pub editor_command: String,
    pub remember_session: bool,
    /// Opt-in remote command-block and directory markers for SSH tabs. The
    /// markers travel over the encrypted SSH PTY, not a separate network port.
    pub ssh_marker_channel: bool,
    /// Local ghost suggestions and the Ctrl+R history palette.
    pub history_suggestions: bool,
    /// Opt-in Kitty graphics protocol image rendering for terminal panes.
    pub terminal_images: bool,
    /// Opt-in live tmux-backed local sessions that survive a repterm restart
    /// and reattach to restored panes when still detached. Off by default.
    pub live_sessions: bool,
    /// Opt-in confirmation preview before risky shell commands are submitted.
    pub command_preview: bool,
    /// Recent command-palette picks, newest first. Stable entry ids keep the
    /// file readable and let removed actions fail closed on load.
    pub palette_history: Vec<String>,
    /// Opt-in agent execute mode. Off by default so the assistant keeps only
    /// proposing commands until the user explicitly enables the approval gate.
    pub agent_exec: bool,
    /// Commands that run without a prompt while agent execute mode is on.
    pub exec_allowlist: Vec<String>,
    /// Require a Linux kernel sandbox (Bubblewrap) for agent commands.
    pub agent_sandbox: bool,
    /// Allow the agent sandbox to use the host network namespace.
    pub agent_sandbox_network: bool,
    /// Extra environment variable names to copy into the agent sandbox.
    /// Names that look like secrets or shell/loader hooks are ignored.
    pub agent_sandbox_env: Vec<String>,
    /// Per-turn tool loop cap: 4, 8 (default), or 16.
    pub agent_max_rounds: u8,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .field("include_terminal_context", &self.include_terminal_context)
            .field("send_session_id", &self.send_session_id)
            .field("selection_requires_shift", &self.selection_requires_shift)
            .field("show_footer", &self.show_footer)
            .field("notify_threshold_secs", &self.notify_threshold_secs)
            .field(
                "focus_on_notification_click",
                &self.focus_on_notification_click,
            )
            .field("theme", &self.theme)
            .field("font_family", &self.font_family)
            .field("font_size", &self.font_size)
            .field("ligatures", &self.ligatures)
            .field("line_height", &self.line_height)
            .field("opacity", &self.opacity)
            .field("cursor_style", &self.cursor_style)
            .field("cursor_blink", &self.cursor_blink)
            .field("links_enabled", &self.links_enabled)
            .field("editor_command", &self.editor_command)
            .field("remember_session", &self.remember_session)
            .field("ssh_marker_channel", &self.ssh_marker_channel)
            .field("history_suggestions", &self.history_suggestions)
            .field("terminal_images", &self.terminal_images)
            .field("live_sessions", &self.live_sessions)
            .field("command_preview", &self.command_preview)
            .field("palette_history", &self.palette_history)
            .field("agent_exec", &self.agent_exec)
            .field("exec_allowlist", &self.exec_allowlist)
            .field("agent_sandbox", &self.agent_sandbox)
            .field("agent_sandbox_network", &self.agent_sandbox_network)
            .field("agent_sandbox_env", &self.agent_sandbox_env)
            .field("agent_max_rounds", &self.agent_max_rounds)
            .finish()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            api_key: String::new(),
            model: String::new(),
            include_terminal_context: false,
            send_session_id: false,
            selection_requires_shift: false,
            show_footer: true,
            notify_threshold_secs: Some(crate::notifications::DEFAULT_THRESHOLD_SECS),
            focus_on_notification_click: true,
            theme: "Dark".to_owned(),
            font_family: String::new(),
            font_size: 14.0,
            ligatures: false,
            line_height: 1.0,
            opacity: 1.0,
            cursor_style: CursorStyle::Block,
            cursor_blink: true,
            links_enabled: false,
            editor_command: String::new(),
            remember_session: false,
            ssh_marker_channel: false,
            history_suggestions: true,
            terminal_images: false,
            live_sessions: false,
            command_preview: false,
            palette_history: Vec::new(),
            agent_exec: false,
            exec_allowlist: crate::exec::DEFAULT_EXEC_ALLOWLIST
                .iter()
                .map(|command| (*command).to_owned())
                .collect(),
            agent_sandbox: false,
            agent_sandbox_network: false,
            agent_sandbox_env: Vec::new(),
            agent_max_rounds: 8,
        }
    }
}

impl Settings {
    /// Only the documented choices are accepted; unknown values fall back to 8.
    pub fn max_tool_rounds(&self) -> usize {
        match self.agent_max_rounds {
            4 => 4,
            16 => 16,
            _ => 8,
        }
    }
}

/// `$XDG_CONFIG_HOME/repterm`, falling back to `~/.config/repterm`.
pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("repterm")
}

/// `$XDG_CONFIG_HOME/repterm/settings.json`, falling back to
/// `~/.config/repterm/settings.json`.
pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

/// Reads settings from `path`, falling back to defaults when the file is
/// missing or cannot be parsed.
pub fn load_from(path: &Path) -> Settings {
    match std::fs::File::open(path) {
        Ok(file) => serde_json::from_reader(file).unwrap_or_default(),
        Err(_) => Settings::default(),
    }
}

pub fn load() -> Settings {
    load_from(&settings_path())
}

impl Settings {
    /// Writes the settings as pretty JSON, creating the parent directory.
    /// On Unix the file is created with mode 0600 because it holds an API key.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(path)?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            file
        };
        #[cfg(not(unix))]
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;

        serde_json::to_writer_pretty(file, self).map_err(std::io::Error::other)
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&settings_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_settings_match_defaults() {
        let example: Settings =
            serde_json::from_str(include_str!("../settings.example.json")).unwrap();
        assert_eq!(example, Settings::default());
    }

    #[test]
    fn defaults_point_to_local_litellm() {
        let s = Settings::default();
        assert_eq!(s.base_url, "http://localhost:4000/v1");
        assert!(s.model.is_empty());
        assert!(!s.include_terminal_context);
        assert!(!s.send_session_id);
        assert!(s.show_footer);
        assert_eq!(
            s.notify_threshold_secs,
            Some(crate::notifications::DEFAULT_THRESHOLD_SECS)
        );
        assert!(s.focus_on_notification_click);
        assert!(!s.links_enabled);
        assert!(s.editor_command.is_empty());
        assert!(!s.remember_session);
        assert!(!s.ssh_marker_channel);
        assert!(s.history_suggestions);
        assert!(!s.terminal_images);
        assert!(!s.live_sessions);
        assert!(!s.command_preview);
        assert!(s.palette_history.is_empty());
        assert!(!s.agent_exec);
        assert_eq!(
            s.exec_allowlist,
            crate::exec::DEFAULT_EXEC_ALLOWLIST
                .iter()
                .map(|command| (*command).to_owned())
                .collect::<Vec<_>>()
        );
        assert!(!s.agent_sandbox);
        assert!(!s.agent_sandbox_network);
        assert!(s.agent_sandbox_env.is_empty());
        assert_eq!(s.agent_max_rounds, 8);
        assert_eq!(s.max_tool_rounds(), 8);
    }

    #[test]
    fn max_tool_rounds_accepts_documented_values_only() {
        for (raw, expected) in [(4, 4), (8, 8), (16, 16), (5, 8)] {
            let settings = Settings {
                agent_max_rounds: raw,
                ..Settings::default()
            };
            assert_eq!(settings.max_tool_rounds(), expected);
        }
    }

    #[test]
    fn missing_or_invalid_file_falls_back_to_defaults() {
        let dir =
            std::env::temp_dir().join(format!("repterm-settings-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("settings.json");
        assert_eq!(load_from(&path).base_url, Settings::default().base_url);
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(load_from(&path).api_key, "");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn save_load_roundtrip_preserves_all_fields() {
        let dir = std::env::temp_dir().join(format!("repterm-roundtrip-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("settings.json");
        let s = Settings {
            base_url: "http://host:4000/v1".into(),
            api_key: "secret".into(),
            model: "gpt-4o-mini".into(),
            include_terminal_context: false,
            send_session_id: true,
            selection_requires_shift: true,
            show_footer: false,
            notify_threshold_secs: None,
            focus_on_notification_click: false,
            theme: "Dracula".into(),
            font_family: "Hack".into(),
            font_size: 16.0,
            ligatures: true,
            line_height: 1.2,
            opacity: 0.8,
            cursor_style: CursorStyle::Beam,
            cursor_blink: false,
            links_enabled: false,
            editor_command: "code --goto {file}:{line}:{col}".into(),
            remember_session: false,
            ssh_marker_channel: true,
            history_suggestions: false,
            terminal_images: true,
            live_sessions: true,
            command_preview: true,
            palette_history: vec!["command.new-tab".into(), "git.branch.main".into()],
            agent_exec: true,
            exec_allowlist: vec!["make test".into(), "git status --short".into()],
            agent_sandbox: true,
            agent_sandbox_network: true,
            agent_sandbox_env: vec!["CARGO_HOME".into()],
            agent_max_rounds: 16,
        };
        s.save_to(&path).unwrap();
        assert_eq!(load_from(&path).api_key, "secret");
        assert!(!load_from(&path).include_terminal_context);
        assert!(load_from(&path).send_session_id);
        assert!(load_from(&path).selection_requires_shift);
        assert!(!load_from(&path).show_footer);
        assert_eq!(load_from(&path).notify_threshold_secs, None);
        assert!(!load_from(&path).focus_on_notification_click);
        assert_eq!(load_from(&path).theme, "Dracula");
        assert_eq!(load_from(&path).font_family, "Hack");
        assert_eq!(load_from(&path).font_size, 16.0);
        assert!(load_from(&path).ligatures);
        assert_eq!(load_from(&path).line_height, 1.2);
        assert_eq!(load_from(&path).opacity, 0.8);
        assert_eq!(load_from(&path).cursor_style, CursorStyle::Beam);
        assert!(!load_from(&path).cursor_blink);
        assert!(!load_from(&path).links_enabled);
        assert_eq!(
            load_from(&path).editor_command,
            "code --goto {file}:{line}:{col}"
        );
        assert!(!load_from(&path).remember_session);
        assert!(load_from(&path).ssh_marker_channel);
        assert!(!load_from(&path).history_suggestions);
        assert!(load_from(&path).terminal_images);
        assert!(load_from(&path).live_sessions);
        assert!(load_from(&path).command_preview);
        assert_eq!(
            load_from(&path).palette_history,
            vec!["command.new-tab".to_owned(), "git.branch.main".to_owned()]
        );
        assert!(load_from(&path).agent_exec);
        assert_eq!(
            load_from(&path).exec_allowlist,
            vec!["make test".to_owned(), "git status --short".to_owned()]
        );
        assert!(load_from(&path).agent_sandbox);
        assert!(load_from(&path).agent_sandbox_network);
        assert_eq!(
            load_from(&path).agent_sandbox_env,
            vec!["CARGO_HOME".to_owned()]
        );
        assert_eq!(load_from(&path).agent_max_rounds, 16);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn partial_file_keeps_present_fields_and_defaults_rest() {
        let dir = std::env::temp_dir().join(format!("repterm-partial-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("settings.json");

        std::fs::write(&path, "{\"api_key\":\"sk-secret\"}").unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.api_key, "sk-secret");
        assert_eq!(loaded.base_url, Settings::default().base_url);
        assert_eq!(loaded.model, Settings::default().model);
        assert_eq!(
            loaded.include_terminal_context,
            Settings::default().include_terminal_context
        );
        assert_eq!(loaded.send_session_id, Settings::default().send_session_id);
        assert_eq!(
            loaded.selection_requires_shift,
            Settings::default().selection_requires_shift
        );
        assert_eq!(loaded.agent_exec, Settings::default().agent_exec);
        assert_eq!(
            loaded.history_suggestions,
            Settings::default().history_suggestions
        );
        assert_eq!(loaded.terminal_images, Settings::default().terminal_images);
        assert_eq!(loaded.live_sessions, Settings::default().live_sessions);
        assert_eq!(loaded.exec_allowlist, Settings::default().exec_allowlist);
        assert_eq!(loaded.command_preview, Settings::default().command_preview);
        assert_eq!(loaded.agent_sandbox, Settings::default().agent_sandbox);
        assert_eq!(
            loaded.agent_sandbox_network,
            Settings::default().agent_sandbox_network
        );
        assert_eq!(
            loaded.agent_sandbox_env,
            Settings::default().agent_sandbox_env
        );

        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(load_from(&path), Settings::default());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn partial_file_keeps_selection_shift_flag() {
        let dir = std::env::temp_dir().join(format!("repterm-shift-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("settings.json");

        std::fs::write(&path, "{\"selection_requires_shift\":true}").unwrap();
        let loaded = load_from(&path);
        assert!(loaded.selection_requires_shift);
        assert_eq!(loaded.base_url, Settings::default().base_url);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn save_repairs_permissions_on_existing_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("repterm-perms-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("settings.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        Settings::default().save_to(&path).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn debug_output_redacts_api_key() {
        let settings = Settings {
            api_key: "sk-secret".into(),
            ..Settings::default()
        };
        let text = format!("{settings:?}");
        assert!(text.contains("<redacted>"));
        assert!(!text.contains("sk-secret"));
    }
}
