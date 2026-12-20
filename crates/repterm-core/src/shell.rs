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

/// bash folds this into the `--rcfile` wrapper used at spawn (see
/// [`bash_wrapper_rcfile`]); it is only typed into the PTY as a fallback when
/// the wrapper file cannot be written.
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
            " REPTERM_EVENTS={path}; __repterm_preexec() {{ printf '\\033]133;B\\007\\033]133;C;%s\\007' \"$1\" >> \"$REPTERM_EVENTS\"; }}; __repterm_precmd() {{ local __repterm_status=$?; printf '\\033]133;D;%s\\007\\033]133;A\\007' \"$__repterm_status\" >> \"$REPTERM_EVENTS\"; printf '\\033]7;file://localhost%s\\007' \"$PWD\" >> \"$REPTERM_EVENTS\"; }}; typeset -ga preexec_functions precmd_functions; (( ${{preexec_functions[(Ie)__repterm_preexec]:-0}} )) || preexec_functions+=(__repterm_preexec); (( ${{precmd_functions[(Ie)__repterm_precmd]:-0}} )) || precmd_functions+=(__repterm_precmd)\n"
        )),
        "fish" => Some(format!(
            " set -g REPTERM_EVENTS {path}; function __repterm_preexec --on-event fish_preexec; printf '\\033]133;B\\007\\033]133;C;%s\\007' $argv[1] >> $REPTERM_EVENTS; end; function __repterm_postexec --on-event fish_postexec; set -l __repterm_status $status; printf '\\033]133;D;%s\\007\\033]133;A\\007' $__repterm_status >> $REPTERM_EVENTS; end; function __repterm_cwd --on-event fish_prompt; printf '\\033]7;file://localhost%s\\007' \"$PWD\" >> $REPTERM_EVENTS; end\n"
        )),
        _ => None,
    }
}

/// Marker file created by a generated zsh `.zshenv` as soon as the wrapper
/// starts, before slow user startup files run. Distinguishes a wrapper that
/// entered startup (and will install hooks later) from one bypassed by
/// `/etc/zshenv`.
pub const ZSH_WRAPPER_STARTED_FILE: &str = ".repterm-started";

/// Marker file created at the top of a generated zsh `.zshrc`. Keeps pending
/// hook verification from falling back on an early prompt (such as a theme's
/// instant prompt) while `.zshrc` is still running.
pub const ZSH_WRAPPER_RC_STARTED_FILE: &str = ".repterm-rc-started";

/// Marker file created by a generated zsh `.zshrc` after the hooks have run,
/// so spawn setup can verify that `/etc/zshenv` did not bypass the wrapper.
pub const ZSH_WRAPPER_READY_FILE: &str = ".repterm-ready";

/// Startup files for a throwaway zsh `ZDOTDIR` wrapper.
///
/// Typing the hook setup into the PTY makes the shell echo it (kernel echo
/// plus the line editor redrawing the executed line), so instead the pane is
/// spawned with `ZDOTDIR` pointing at a generated directory whose `.zshenv`
/// and `.zshrc` source the user's real startup files and then run `hooks`.
/// The wrapper restores the user's `ZDOTDIR` (or unsets it when it was never
/// set) before each real startup file runs, so user configs never see the
/// temporary directory and nested shells are unaffected. Changes the user's
/// `.zshenv`/`.zprofile` makes to `ZDOTDIR` become the real one. Returns
/// `(file name, contents)` pairs.
pub fn zsh_wrapper_files(
    wrapper_dir: &Path,
    initial_zdotdir: &Path,
    zdotdir_was_set: bool,
    hooks: &str,
) -> Vec<(&'static str, String)> {
    let wrapper = shell_single_quote(&wrapper_dir.to_string_lossy());
    let initial = shell_single_quote(&initial_zdotdir.to_string_lossy());
    let started = shell_single_quote(&wrapper_dir.join(ZSH_WRAPPER_STARTED_FILE).to_string_lossy());
    let rc_started = shell_single_quote(
        &wrapper_dir
            .join(ZSH_WRAPPER_RC_STARTED_FILE)
            .to_string_lossy(),
    );
    let ready = shell_single_quote(&wrapper_dir.join(ZSH_WRAPPER_READY_FILE).to_string_lossy());
    let was_set = if zdotdir_was_set { "1" } else { "0" };
    // Continue pointing ZDOTDIR at the wrapper only when zsh will read the
    // next wrapper file. If a user startup file disabled RCS, restore the real
    // ZDOTDIR before returning so neither nested shells nor child processes
    // inherit the temporary wrapper directory.
    let export_wrapper = format!(
        "if [[ -o rcs ]]; then\n  export ZDOTDIR={wrapper}\nelse\n  if [[ \"$__repterm_zdotdir_was_set\" == \"1\" ]]; then\n    export ZDOTDIR=\"$__repterm_real_zdotdir\"\n  else\n    unset ZDOTDIR\n  fi\n  unset __repterm_initial_zdotdir __repterm_real_zdotdir __repterm_zdotdir_was_set\nfi\n"
    );
    // User startup files must see the ZDOTDIR that was active before the
    // wrapper was injected, not the wrapper directory itself. Restore it (or
    // unset it when it was originally absent) before each sourced file, then
    // capture any change the user file made and point ZDOTDIR back at the
    // wrapper so zsh reads the next generated file from this directory.
    let zshenv = format!(
        "# Generated by repterm: wrapper ZDOTDIR so the OSC 133 hooks load at\n# shell startup instead of being typed (and echoed) into the terminal.\n: > {started}\n__repterm_initial_zdotdir={initial};\n__repterm_zdotdir_was_set={was_set};\nif [[ \"$__repterm_initial_zdotdir\" == {wrapper} ]]; then\n  __repterm_initial_zdotdir=\"\"\n  __repterm_zdotdir_was_set=0\nfi\nif [[ \"$__repterm_zdotdir_was_set\" == \"1\" ]]; then\n  export ZDOTDIR=\"$__repterm_initial_zdotdir\"\nelse\n  unset ZDOTDIR\nfi\nif [[ -n \"$__repterm_initial_zdotdir\" && -f \"$__repterm_initial_zdotdir/.zshenv\" ]]; then\n  source \"$__repterm_initial_zdotdir/.zshenv\"\nfi\nif [[ -n \"${{ZDOTDIR+x}}\" ]]; then\n  __repterm_real_zdotdir=\"$ZDOTDIR\"\n  __repterm_zdotdir_was_set=1\nelse\n  __repterm_real_zdotdir=\"${{HOME:-$__repterm_initial_zdotdir}}\"\n  __repterm_zdotdir_was_set=0\nfi\n{export_wrapper}"
    );
    let zprofile = format!(
        "# Generated by repterm: wrapper ZDOTDIR (see .zshenv).\n__repterm_real_zdotdir=\"${{__repterm_real_zdotdir:-${{HOME:-$__repterm_initial_zdotdir}}}}\"\nif [[ \"${{__repterm_zdotdir_was_set:-0}}\" == \"1\" ]]; then\n  export ZDOTDIR=\"$__repterm_real_zdotdir\"\nelse\n  unset ZDOTDIR\nfi\nif [[ -n \"$__repterm_real_zdotdir\" && -f \"$__repterm_real_zdotdir/.zprofile\" ]]; then\n  source \"$__repterm_real_zdotdir/.zprofile\"\nfi\nif [[ -n \"${{ZDOTDIR+x}}\" ]]; then\n  __repterm_real_zdotdir=\"$ZDOTDIR\"\n  __repterm_zdotdir_was_set=1\nelse\n  __repterm_real_zdotdir=\"${{HOME:-$__repterm_initial_zdotdir}}\"\n  __repterm_zdotdir_was_set=0\nfi\n{export_wrapper}"
    );
    let mut zshrc = format!(
        "# Generated by repterm: wrapper ZDOTDIR (see .zshenv).\n: > {rc_started}\n__repterm_real_zdotdir=\"${{__repterm_real_zdotdir:-${{HOME:-$__repterm_initial_zdotdir}}}}\"\nif [[ \"${{__repterm_zdotdir_was_set:-0}}\" == \"1\" ]]; then\n  export ZDOTDIR=\"$__repterm_real_zdotdir\"\nelse\n  unset ZDOTDIR\nfi\nif [[ -n \"$__repterm_real_zdotdir\" && -f \"$__repterm_real_zdotdir/.zshrc\" ]]; then\n  source \"$__repterm_real_zdotdir/.zshrc\"\nfi\nunset __repterm_initial_zdotdir __repterm_real_zdotdir __repterm_zdotdir_was_set\n{hooks}"
    );
    if !zshrc.ends_with('\n') {
        zshrc.push('\n');
    }
    // Only mark the wrapper ready once the hooks above have actually been
    // installed; a user config that disables rcs or exits early must fall
    // through to the PTY fallback instead of claiming hooks are active.
    zshrc.push_str(&format!(": > {ready}\n"));
    vec![
        (".zshenv", zshenv),
        (".zprofile", zprofile),
        (".zshrc", zshrc),
    ]
}

/// Contents of the bash `--rcfile` wrapper used at spawn: source the user's
/// real `~/.bashrc`, then run repterm's history/hook setup. Bash already
/// sources `SYS_BASHRC` (`/etc/bash.bashrc`) before `--rcfile` on common
/// distributions, so the wrapper must not source the system rc file again.
/// Loading setup this way keeps it out of the terminal entirely; typing it
/// into the PTY made bash echo the setup line(s) above the first prompt.
pub fn bash_wrapper_rcfile(history_setup: Option<&str>, hooks: Option<&str>) -> String {
    let mut content = String::from(
        "# Generated by repterm: rcfile wrapper so setup loads at shell startup\n# instead of being typed (and echoed) into the terminal.\nif [[ -n \"${HOME:-}\" && -f \"$HOME/.bashrc\" ]]; then\n  . \"$HOME/.bashrc\"\nfi\n",
    );
    for setup in [history_setup, hooks].into_iter().flatten() {
        content.push_str(setup);
        if !setup.ends_with('\n') {
            content.push('\n');
        }
    }
    content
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
        assert!(zsh.contains("preexec_functions[(Ie)__repterm_preexec]"));
        assert!(zsh.contains("precmd_functions[(Ie)__repterm_precmd]"));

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
    fn zsh_wrapper_sources_user_files_and_restores_zdotdir() {
        let hooks =
            notification_setup_command("/usr/bin/zsh", std::path::Path::new("/tmp/repterm-events"))
                .unwrap();
        let files = zsh_wrapper_files(
            std::path::Path::new("/tmp/repterm-zdotdir"),
            std::path::Path::new("/home/user"),
            false,
            &hooks,
        );
        let by_name: std::collections::HashMap<&str, &str> = files
            .iter()
            .map(|(name, contents)| (*name, contents.as_str()))
            .collect();
        let zshenv = by_name[".zshenv"];
        assert!(zshenv.contains("__repterm_initial_zdotdir='/home/user'"));
        assert!(zshenv.contains("__repterm_zdotdir_was_set=0"));
        assert!(zshenv
            .contains("if [[ \"$__repterm_initial_zdotdir\" == '/tmp/repterm-zdotdir' ]]; then"));
        assert!(zshenv.contains("source \"$__repterm_initial_zdotdir/.zshenv\""));
        assert!(zshenv.contains("if [[ -o rcs ]]; then"));
        assert!(zshenv.contains("ZDOTDIR='/tmp/repterm-zdotdir'"));
        assert!(zshenv.contains(": > '/tmp/repterm-zdotdir/.repterm-started'"));
        assert!(!zshenv.contains(".repterm-ready"));
        let started_at = zshenv
            .find(": > '/tmp/repterm-zdotdir/.repterm-started'")
            .unwrap();
        let zshenv_source = zshenv
            .find("source \"$__repterm_initial_zdotdir/.zshenv\"")
            .unwrap();
        assert!(started_at < zshenv_source);
        let zshenv_restore = zshenv.find("unset ZDOTDIR").unwrap();
        let zshenv_rcs = zshenv.find("if [[ -o rcs ]]; then").unwrap();
        let zshenv_wrapper = zshenv
            .find("export ZDOTDIR='/tmp/repterm-zdotdir'")
            .unwrap();
        assert!(zshenv_restore < zshenv_source);
        assert!(zshenv_source < zshenv_rcs && zshenv_rcs < zshenv_wrapper);
        // With RCS disabled, the earlier restore must be repeated before
        // returning so child shells never inherit the temporary wrapper.
        let disabled_restore = zshenv
            .find("else\n  if [[ \"$__repterm_zdotdir_was_set\" == \"1\" ]]")
            .unwrap();
        assert!(zshenv_wrapper < disabled_restore);
        assert!(zshenv[disabled_restore..].contains("unset ZDOTDIR"));
        assert!(zshenv[disabled_restore..].contains(
            "unset __repterm_initial_zdotdir __repterm_real_zdotdir __repterm_zdotdir_was_set"
        ));

        let zprofile = by_name[".zprofile"];
        assert!(zprofile.contains(".zprofile"));
        assert!(zprofile.contains("if [[ -o rcs ]]; then"));
        let zprofile_restore = zprofile.find("unset ZDOTDIR").unwrap();
        let zprofile_source = zprofile
            .find("source \"$__repterm_real_zdotdir/.zprofile\"")
            .unwrap();
        let zprofile_rcs = zprofile.find("if [[ -o rcs ]]; then").unwrap();
        let zprofile_wrapper = zprofile
            .find("export ZDOTDIR='/tmp/repterm-zdotdir'")
            .unwrap();
        assert!(zprofile_restore < zprofile_source);
        assert!(zprofile_source < zprofile_rcs && zprofile_rcs < zprofile_wrapper);

        let zshrc = by_name[".zshrc"];
        // ZDOTDIR is restored (or unset) before the real .zshrc is sourced,
        // and the helpers are dropped before the hooks run.
        let rc_started_at = zshrc
            .find(": > '/tmp/repterm-zdotdir/.repterm-rc-started'")
            .unwrap();
        let restore = zshrc.find("unset ZDOTDIR").unwrap();
        let source_real = zshrc
            .find("source \"$__repterm_real_zdotdir/.zshrc\"")
            .unwrap();
        let hooks_at = zshrc.find("REPTERM_EVENTS=").unwrap();
        let ready_at = zshrc
            .find(": > '/tmp/repterm-zdotdir/.repterm-ready'")
            .unwrap();
        assert!(rc_started_at < restore && restore < source_real);
        assert!(source_real < hooks_at && hooks_at < ready_at);
        assert!(zshrc.contains("__repterm_zdotdir_was_set:-0"));
        assert!(zshrc.contains("precmd_functions"));

        let files = zsh_wrapper_files(
            std::path::Path::new("/tmp/repterm-zdotdir"),
            std::path::Path::new("/home/user/.config/zsh"),
            true,
            &hooks,
        );
        let zshenv = &files[0].1;
        assert!(zshenv.contains("__repterm_zdotdir_was_set=1"));
        assert!(zshenv.contains("'/home/user/.config/zsh'"));
    }

    #[test]
    fn bash_wrapper_sources_user_bashrc_then_setup() {
        let history = history_setup_command("/bin/bash").unwrap();
        let hooks =
            notification_setup_command("/bin/bash", std::path::Path::new("/tmp/repterm-events"))
                .unwrap();
        let rcfile = bash_wrapper_rcfile(Some(&history), Some(&hooks));
        let user_rc = rcfile.find(". \"$HOME/.bashrc\"").unwrap();
        let history_at = rcfile.find("HISTCONTROL=").unwrap();
        let hooks_at = rcfile.find("REPTERM_EVENTS=").unwrap();
        assert!(user_rc < history_at && history_at < hooks_at);
        assert!(!rcfile.contains("/etc/bash.bashrc"));
        assert!(rcfile.ends_with('\n'));

        let history_only = bash_wrapper_rcfile(Some(&history), None);
        assert!(history_only.contains("HISTCONTROL="));
        assert!(!history_only.contains("REPTERM_EVENTS"));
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
