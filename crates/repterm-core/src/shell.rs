use std::path::Path;

pub fn resolve_shell(shell: Option<&str>) -> String {
    #[cfg(windows)]
    {
        let _ = shell;
        "cmd.exe".to_owned()
    }
    #[cfg(not(windows))]
    {
        match shell {
            Some(value) if !value.trim().is_empty() => value.to_owned(),
            _ => "/bin/sh".to_owned(),
        }
    }
}

pub fn shell_name(shell: &str) -> &str {
    shell.rsplit('/').next().unwrap_or(shell)
}

/// The agent execute wrapper needs both POSIX `printf`/`$?` and the OSC 133
/// prompt hooks. The wrapper itself is only enabled for bash and zsh; other
/// shells stay disabled instead of injecting a script whose completion we
/// cannot track. Prompt hooks still cover fish for command blocks.
pub fn supports_exec_wrapper(shell: &str) -> bool {
    #[cfg(windows)]
    {
        let _ = shell;
        false
    }
    #[cfg(not(windows))]
    {
        matches!(shell_name(shell), "bash" | "zsh")
    }
}

/// zsh can enable this at spawn time, so no setup line is echoed into the terminal.
pub fn shell_args(shell: &str) -> Vec<String> {
    match shell_name(shell) {
        "zsh" => vec!["-o".to_owned(), "HIST_IGNORE_SPACE".to_owned()],
        _ => Vec::new(),
    }
}

/// bash has no spawn-time equivalent, so it needs one setup line at startup.
pub fn history_setup_command(shell: &str) -> Option<String> {
    match shell_name(shell) {
        "bash" => Some("HISTCONTROL=\"${HISTCONTROL:+$HISTCONTROL:}ignorespace\"\n".to_owned()),
        _ => None,
    }
}

/// alacritty_terminal does not expose OSC 133/633 callbacks, so repterm mirrors
/// those prompt and command markers into a per-tab file with lightweight shell
/// hooks. The hooks are plain prompt functions and do not wrap or replace the
/// user's shell. `C`/`D` delimit command output; `A`/`B` are optional prompt
/// boundary hints that are informational only today (bash emits `B` before
/// PS1), so command blocks key off `C`/`D` and work with any prompt theme,
/// including Oh My Zsh's default.
pub fn notification_setup_command(shell: &str, events: &Path) -> Option<String> {
    let path = shell_single_quote(&events.to_string_lossy());
    match shell_name(shell) {
        "bash" => Some(format!(
            " REPTERM_EVENTS={path}; __repterm_in_command=0; __repterm_in_prompt=0; __repterm_last_status=0; __repterm_prev_debug=$(trap -p DEBUG); __repterm_prev_debug=${{__repterm_prev_debug#trap -- }}; __repterm_prev_debug=${{__repterm_prev_debug% DEBUG}}; __repterm_prev_debug=${{__repterm_prev_debug#\\'}}; __repterm_prev_debug=${{__repterm_prev_debug%\\'}}; __repterm_preexec() {{ if [ -n \"$__repterm_prev_debug\" ]; then eval \"$__repterm_prev_debug\"; fi; if [ \"$__repterm_in_prompt\" = 1 ]; then return; fi; if [ \"$__repterm_in_command\" = 0 ]; then __repterm_in_command=1; printf '\\033]133;C;%s\\007' \"$BASH_COMMAND\" >> \"$REPTERM_EVENTS\"; fi; }}; __repterm_precmd() {{ __repterm_last_status=$?; __repterm_in_prompt=1; if [ \"$__repterm_in_command\" = 1 ]; then __repterm_in_command=0; printf '\\033]133;D;%s\\007' \"$__repterm_last_status\" >> \"$REPTERM_EVENTS\"; fi; printf '\\033]133;A\\007' >> \"$REPTERM_EVENTS\"; printf '\\033]7;file://localhost%s\\007' \"$PWD\" >> \"$REPTERM_EVENTS\"; return \"$__repterm_last_status\"; }}; __repterm_prompt_done() {{ __repterm_in_prompt=0; printf '\\033]133;B\\007' >> \"$REPTERM_EVENTS\"; return \"$__repterm_last_status\"; }}; if [[ \"$(declare -p PROMPT_COMMAND 2>/dev/null)\" == \"declare -a\"* ]]; then PROMPT_COMMAND=(__repterm_precmd \"${{PROMPT_COMMAND[@]}}\" __repterm_prompt_done); else PROMPT_COMMAND=\"__repterm_precmd\"$'\\n'\"${{PROMPT_COMMAND}}\"$'\\n\\n'__repterm_prompt_done; fi; __repterm_in_command=1; trap '__repterm_preexec' DEBUG\n"
        )),
        "zsh" => Some(format!(
            " REPTERM_EVENTS={path}; __repterm_preexec() {{ printf '\\033]133;B\\007\\033]133;C;%s\\007' \"$1\" >> \"$REPTERM_EVENTS\"; }}; __repterm_precmd() {{ local __repterm_status=$?; printf '\\033]133;D;%s\\007\\033]133;A\\007' \"$__repterm_status\" >> \"$REPTERM_EVENTS\"; printf '\\033]7;file://localhost%s\\007' \"$PWD\" >> \"$REPTERM_EVENTS\"; }}; preexec_functions+=(__repterm_preexec); precmd_functions+=(__repterm_precmd)\n"
        )),
        "fish" => Some(format!(
            " set -g REPTERM_EVENTS {path}; function __repterm_preexec --on-event fish_preexec; printf '\\033]133;B\\007\\033]133;C;%s\\007' $argv[1] >> $REPTERM_EVENTS; end; function __repterm_postexec --on-event fish_postexec; set -l __repterm_status $status; printf '\\033]133;D;%s\\007\\033]133;A\\007' $__repterm_status >> $REPTERM_EVENTS; end; function __repterm_cwd --on-event fish_prompt; printf '\\033]7;file://localhost%s\\007' \"$PWD\" >> $REPTERM_EVENTS; end\n"
        )),
        _ => None,
    }
}

fn shell_single_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Agent prompts are shown with `!` in the terminal, so their history entries
/// keep that prefix too, even when sent from an ongoing agent conversation.
pub fn history_entry_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.starts_with('!') {
        trimmed.to_owned()
    } else {
        format!("!{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn uses_shell_when_present() {
        assert_eq!(resolve_shell(Some("/bin/bash")), "/bin/bash");
    }

    #[cfg(not(windows))]
    #[test]
    fn empty_shell_falls_back() {
        assert_eq!(resolve_shell(Some("")), "/bin/sh");
    }

    #[cfg(not(windows))]
    #[test]
    fn whitespace_shell_falls_back() {
        assert_eq!(resolve_shell(Some("   ")), "/bin/sh");
    }

    #[cfg(not(windows))]
    #[test]
    fn missing_shell_falls_back() {
        assert_eq!(resolve_shell(None), "/bin/sh");
    }

    #[cfg(windows)]
    #[test]
    fn ignores_shell_on_windows() {
        assert_eq!(resolve_shell(Some("/usr/bin/bash")), "cmd.exe");
    }

    #[test]
    fn zsh_enables_ignore_space_at_spawn() {
        assert_eq!(
            shell_args("/usr/bin/zsh"),
            vec!["-o".to_owned(), "HIST_IGNORE_SPACE".to_owned()]
        );
        assert!(shell_args("/bin/bash").is_empty());
    }

    #[test]
    fn only_bash_needs_a_setup_line() {
        assert_eq!(
            history_setup_command("/bin/bash").as_deref(),
            Some("HISTCONTROL=\"${HISTCONTROL:+$HISTCONTROL:}ignorespace\"\n")
        );
        assert_eq!(history_setup_command("/usr/bin/zsh"), None);
    }

    #[test]
    fn notification_hooks_emit_osc_133_for_supported_shells() {
        let path = std::path::Path::new("/tmp/repterm-events");
        let bash = notification_setup_command("/bin/bash", path).unwrap();
        assert!(bash.contains("133;D;"));
        assert!(bash.contains("133;A"));
        assert!(bash.contains("133;B"));
        assert!(bash.contains("133;C;"));
        assert!(bash.contains("PROMPT_COMMAND"));
        assert!(bash.contains("trap -p DEBUG"));
        assert!(bash.contains("__repterm_prev_debug"));
        assert!(bash.contains("__repterm_prompt_done"));
        assert!(bash.contains("declare -a"));
        assert!(bash.contains("$'\\n\\n'__repterm_prompt_done"));
        assert!(!bash.contains("&;"));
        assert!(bash.contains("'/tmp/repterm-events'"));
        assert!(bash.contains("7;file://localhost%s"));

        let zsh = notification_setup_command("/usr/bin/zsh", path).unwrap();
        assert!(zsh.contains("133;D;"));
        assert!(zsh.contains("133;A"));
        assert!(zsh.contains("133;B"));
        assert!(zsh.contains("133;C;"));
        assert!(zsh.contains("7;file://localhost%s"));
        assert!(zsh.contains("precmd_functions"));

        let fish = notification_setup_command("/usr/bin/fish", path).unwrap();
        assert!(fish.contains("133;D;"));
        assert!(fish.contains("133;A"));
        assert!(fish.contains("fish_postexec"));
        assert!(fish.contains("7;file://localhost%s"));

        assert!(notification_setup_command("/bin/sh", path).is_none());
    }

    #[test]
    fn exec_wrapper_shells_have_prompt_hooks() {
        #[cfg(not(windows))]
        assert!(supports_exec_wrapper("/bin/bash"));
        #[cfg(not(windows))]
        assert!(supports_exec_wrapper("/bin/zsh"));
        assert!(!supports_exec_wrapper("/bin/sh"));
        assert!(!supports_exec_wrapper("/bin/dash"));
        assert!(!supports_exec_wrapper("/usr/bin/fish"));
        #[cfg(windows)]
        assert!(!supports_exec_wrapper("cmd.exe"));
    }

    #[test]
    fn history_entries_always_start_with_bang() {
        assert_eq!(
            history_entry_text("tell me what's there"),
            "!tell me what's there"
        );
        assert_eq!(
            history_entry_text(" !tell me what's there "),
            "!tell me what's there"
        );
        assert_eq!(history_entry_text("!!thing"), "!!thing");
    }
}
