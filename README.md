# repterm

[![ci](https://github.com/arepresas/repterm/actions/workflows/ci.yml/badge.svg)](https://github.com/arepresas/repterm/actions/workflows/ci.yml)
[![release](https://github.com/arepresas/repterm/actions/workflows/release.yml/badge.svg)](https://github.com/arepresas/repterm/actions/workflows/release.yml)

A fast, simple terminal emulator built with Rust, egui, and egui_term.

## Platform support

Linux is the fully supported platform. macOS and Windows are **build-only
release targets**: CI compiles them and releases publish archives, but the test
suite runs on Linux, so the cross-platform terminal/UI and basic workflows are
available without end-to-end platform testing or native integration promises.

| Feature | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Terminal, tabs, panes, workspaces, SSH, workflows, Git and AI chat | Supported | Build-only | Build-only |
| Desktop notifications on long tasks | Supported via XDG/zbus (`notify-rust`); a missing notification service logs a warning and tab badges still update | Unsupported; tab badges still update | Unsupported; tab badges still update |
| Session footer CPU/RAM sampling | Supported from `/proc/self` | Unsupported; footer shows `CPU n/a (Linux only)` and `RAM n/a (Linux only)` | Unsupported; footer shows `CPU n/a (Linux only)` and `RAM n/a (Linux only)` |
| Session footer clock | Supported (Unix local time) | Supported (Unix local time) | Unsupported; footer shows `clock n/a (Unix only)` |
| Process/services/journal, listening-ports and container/Kubernetes panels | Supported (with their tool requirements) | Unavailable; panel reports Linux-only | Unavailable; panel reports Linux-only |
| Agent kernel sandbox (`agent_sandbox`) | Supported with Bubblewrap; a required sandbox fails closed when unavailable | Unsupported; required sandbox fails closed | Unsupported; required sandbox fails closed |
| Agent filesystem TOCTOU protection | Supported (`openat2`, with `openat` fallback) | Supported (`openat` fallback) | Unsupported; filesystem tools fail closed |
| Agent execute mode | Supported for local bash and zsh panes | Supported for local bash and zsh panes | Unsupported; exec reports that agent execute mode requires bash or zsh |

The Settings window states when desktop notifications are unavailable on the
current platform, and unsupported footer measurements use explicit `n/a`
labels instead of placeholder values.

## Features

- Multiple tabs with keyboard and mouse controls
- Up to four split panes per tab with independent PTYs and optional broadcast input
- Session restore with named workspaces, autosave every 10 seconds and crash recovery
- SSH tabs from `~/.ssh/config` with a host indicator, optional startup command and opt-in remote command markers
- Project environment detection for `.envrc`, mise and Nix with explicit loading, redacted change previews and a footer/palette source indicator
- Built-in Dark, Light, Solarized, Dracula, Catppuccin and Warp themes, plus custom JSON themes
- Font family/size, line height, ligatures, cursor style and terminal opacity controls with live preview
- Opt-in Kitty graphics protocol images with bounded decoding, memory limits and explicit compatibility limitations
- A compact bottom footer with the active directory, shell, tab/pane, model, clock and shortcut hints, plus CPU/RAM sampling on Linux
- Git and GitHub status in a bar below the tabs
- Optional Ctrl/Cmd+Click links for `file:line`, URLs, GitHub PRs and `#issue` references in scrollback
- Clickable branch chip with a searchable local/remote branch picker
- Clickable changes chip with a staged/unstaged file list and unified diffs
- AI chat mode backed by a LiteLLM proxy, with streaming answers and repository context
- Optional agent execute mode with per-command approval cards and a conservative command policy
- OSC 52 clipboard support
- Local shell history ghost suggestions and `Ctrl+R` fuzzy history search
- Opt-in, advisory confirmation previews for risky `rm`, `find -delete`, and Git checkout/restore commands
- `Ctrl+K` (empty prompt) or `Ctrl+Shift+P` command palette for actions, tabs, branches, AI prompts and settings
- Reusable YAML/JSON workflows with preview, parameters, per-step Run and import/export
- Desktop notifications (Linux-only) and red/green tab badges for long-running background commands
- Command blocks with grouped output, copy, re-run, test-result summaries and targeted reruns, failure explanations, and bookmarks
- View-only log follow mode with severity/regex filters, pause/resume, relative timestamps, and line bookmarks
- Explicit opt-in asciicast v2 terminal session recording with review, redaction and local-only saving
- Local structured compiler, test-runner and linter diagnostics in a problems panel
- Offline command explanations from installed `man` pages and an optional cached `tldr` client
- Linux process, systemd service and journal panel with explicit confirmation for mutating actions
- Linux listening-ports view with process, pane/project association, URL opening and confirmed termination
- Linux Docker/Podman container and Kubernetes workflow panel with explicit targets and confirmation
- Configurable shell via the `SHELL` environment variable (Oh My Zsh recommended — see [Shell setup](#shell-setup-oh-my-zsh))

## Controls

| Action | Shortcut |
| --- | --- |
| New tab | `Ctrl+T` |
| Close tab | `Ctrl+W`, `Ctrl+Delete`, middle-click, or the `×` button |
| Previous tab | `Ctrl+PageUp` |
| Next tab | `Ctrl+PageDown` |
| Pane prefix | `Ctrl+D`, then the key below |
| Split vertically (side by side) | `Ctrl+D`, `V` |
| Split horizontally (stacked) | `Ctrl+D`, `H` |
| Close pane | `Ctrl+D`, `X` |
| Focus previous / next pane | `Ctrl+D`, `←`/`↑` / `→`/`↓` |
| Resize panes | Drag the divider between panes |
| Toggle broadcast input | `Ctrl+D`, `B` |
| Command palette | `Ctrl+K` at an empty prompt, or `Ctrl+Shift+P` |
| Toggle problems panel | `Ctrl+Shift+D` |
| Cancel pane prefix | `Esc` |
| Find in active pane scrollback | `Ctrl+F` |
| Find with regex | `Ctrl+Shift+F` |
| Recall the last search | `Ctrl+F3` |
| Next / previous search match | `Enter` / `Shift+Enter`, `F3` / `Shift+F3` |
| Close search and return to terminal | `Esc` |
| Fuzzy history search | `Ctrl+R` |
| Accept ghost suggestion | `→` |
| Dismiss ghost suggestion | `Esc` |
| Delete word | `Ctrl+Backspace` |
| Toggle AI chat / terminal | `Ctrl+Shift+Enter` |
| Ask AI without leaving the terminal | `!question`, then `Enter` |
| Run a proposed command from AI chat | `!command`, then `Enter` |
| Send a chat message | `Enter` |
| Newline in the chat | `Shift+Enter` |
| Recall sent chat messages | `↑` / `↓` in the composer |
| Cancel a streaming answer | "Cancel" button in the chat |
| Copy selected text | Drag to select, then release the mouse (`Shift`+drag when "Selection requires Shift" is on), or `Ctrl+Shift+C` |
| Open file, URL, PR or issue link | `Ctrl+Click` (`Cmd+Click` on macOS) |
| Paste into terminal or chat | `Ctrl+Shift+V` |
| Cut in chat | `Ctrl+Shift+X` |

`Ctrl+C`, `Ctrl+V` and `Ctrl+X` are sent to the running program, so shortcuts inside TUIs such as nano keep working.

### Command palette

Press `Ctrl+Shift+P`, or `Ctrl+K` at an empty shell prompt, to open the command palette. Type to filter actions by fuzzy subsequence, use `↑`/`↓` to move, `Enter` to run and `Esc` to close. Entries are grouped into Commands, Workflows, Workspaces, Tabs, Git, AI and Settings, and each row shows the matching shortcut or UI location. The palette matches tab titles and directories, current and local/remote git branches, and the listed actions. Recent picks are ranked first within each section and stored as `palette_history` in `settings.json`. Every entry calls the same handler as its shortcut, button or menu action, and closing the palette returns focus to the active terminal.

### SSH connections

Open the command palette and choose **Connect to SSH host…** to pick an entry
from `~/.ssh/config`. The picker filters by `Host` alias, host name or user and
shows the host, user, port and `IdentityFile` declared in that host's own
block. It does not follow `Include` directives or merge global and `Host *`
defaults; OpenSSH still resolves those when it connects. The picker offers the
entry's `RemoteCommand` as an optional startup command, which you can edit
before connecting. repterm opens the session in a normal tab and runs the
system `ssh` client with the selected alias (`ssh -t -o RemoteCommand=none <alias> [command]`), so
OpenSSH keeps handling passwords, agents, `known_hosts`, jump hosts and private
keys. Always passing `-o RemoteCommand=none` keeps a config `RemoteCommand`
from replacing the interactive shell or conflicting with a startup command. repterm does not persist passwords or private key contents;
the settings file only holds the marker opt-in, and saved workspaces store the
host alias and connection metadata, never the startup command.

Remote tabs are always labeled with `ssh <user@host>` in the tab bar and footer
and never expose the remote path to local file, git or link actions. Remote
directory tracking comes from prompt titles such as `user@host:~/src`. Command
blocks, task state and precise directory updates need the opt-in **Remote
command markers** setting (`ssh_marker_channel`), which the picker's
per-connection checkbox defaults to and can enable for a single host. Markers
are emitted by remote bash, zsh or fish prompt hooks as terminal title
sequences inside the encrypted SSH PTY; repterm consumes them through the same
OSC command buffer as local shells. The marker probe waits until no password,
passphrase or host-key prompt is on screen and is retried after
authentication, so those prompts keep working. No extra port, socket or network
service is opened. A startup command replaces the interactive remote shell, so
markers are disabled for that connection. For unsupported remote shells or
disabled markers, command blocks and task notifications stay explicitly
unavailable for that tab.

A failed authentication, unreachable host or dropped connection leaves the tab
open with its output and changes the title to `host (SSH connection failed)` or
`host (disconnected, exit N)`. Pick the host again to reconnect in a new tab;
existing remote tabs are restored as remote tabs when **Remember session** is
on, but their startup command is not replayed.

### Project environments

repterm detects common project environment files in the active tab's directory
or its nearest parent without reading or executing them: `.envrc` (direnv),
`mise.toml`, `.mise.toml`, `mise.local.toml`, `.config/mise/config.toml` and
`.config/mise/config.local.toml` (mise), `flake.nix` and `shell.nix` (Nix).
Detection only checks file metadata and never executes project files. Open the
command palette and choose **Project environment…** to
see each detected source and its `not loaded` or `loaded` state. The footer
also shows `env <tool> <source> <state>` while a supported environment is
detected or active.

Loading is explicit: selecting **Load environment** shows the exact command
and working directory first, warns that project-controlled configuration such
as `.envrc` or `flake.nix` may run, and starts the tool only after you confirm.
The built-in commands are `direnv export json`, `mise env --json`,
`nix develop --command env -0` and `nix-shell --run 'env -0'`. A load can be
cancelled and times out after 30 seconds. Missing tools, blocked `.envrc`
files, invalid output and non-zero
exits produce actionable errors instead of leaving a half-loaded environment.

The change list shows variable names and display values; values whose key or
shape looks sensitive are shown as `<redacted>`. Raw values stay in memory only
long enough to start a new tab: they are never written to session files, logs
or chat context. **Open new tab in this environment** starts a fresh shell with
the loaded variables while existing tabs stay unchanged. The environment is not
persisted or replayed by session restore, so every new repterm run requires an
explicit load again.

### Workflows

Store reusable command sequences under `$XDG_CONFIG_HOME/repterm/workflows/`
(or `~/.config/repterm/workflows/`) as `.yaml`, `.yml` or `.json` files. Each
workflow has a `name`, a `description`, optional `params`, and ordered `steps`
with `cmd`, `cwd` and `confirm`. Type `>fix-ci` in the palette to preview the
steps. `Insert` writes one command into the shell buffer, `Insert all` (or
`Enter`) writes the chain without running it, `Run` executes one step, and
`Run all` is only available when every step sets `confirm: false`. Opening a
workflow never executes anything.

Parameters use `{{branch}}` or `{{issue}}` in `cmd` or `cwd`. The preview asks
for each value once and reuses it for every step. Typing `!workflow fix-ci` in
the terminal or chat asks the assistant to fill the parameters from the branch,
git status and changed files.

Share workflows with `repterm workflow export <file> [name]` and
`repterm workflow import <file>`. Export writes YAML by default and JSON when
the file ends in `.json`; import accepts a single workflow or a pack. A Rust
example pack ships at [`workflows/rust.json`](workflows/rust.json). See
[docs/WORKFLOWS.md](docs/WORKFLOWS.md) for the authoring guide.

### Split panes

Panes form a mixed-orientation split tree: `Ctrl+D`, `V` splits the focused pane side by side and `Ctrl+D`, `H` stacks it below the focused pane, without changing the other splits. Drag a divider between panes with the mouse to resize them; each pane keeps a minimum width or height, and nested splits preserve their own sizes. Panes share the tab's directory and git bar; switching focus updates both to the focused pane. A new pane starts in the active pane's directory. Up to four panes are supported per tab. Broadcast mode sends keyboard input to every pane in the tab and is shown in the tab bar and footer; press `Esc` or `Ctrl+D`, `B` to leave it. Closing a pane whose process is still running asks for confirmation. `Ctrl+D` is the pane prefix, so run `exit` in the shell instead of using it as end-of-file.

## Sessions and workspaces

repterm autosaves the open tabs, pane split tree (mixed orientations and divider sizes), active pane, directories and titles every 10 seconds and on a normal exit to per-workspace files under `$XDG_DATA_HOME/repterm/workspaces/` (or `~/.local/share/repterm/workspaces/`). Each workspace has its own file and a process lock, so instances started with different `--workspace` names never overwrite each other. The next launch restores the layout and starts each shell in its saved directory when the shell reports a path-shaped title. Each workspace file records a schema version: Version 2 is the current format, while unversioned and Version 1 single-axis session files are migrated deterministically to the split tree on load with their workspace, pane, bookmark and clean-exit fields preserved. Files with an unsupported newer version or corrupt JSON are not loaded: repterm shows a saved-session warning, keeps a byte-for-byte recovery copy (`<file>.json.bak`) beside the original, and refuses to overwrite the unreadable file on autosave. Clear session removes saved workspace files but leaves recovery copies in place. Session persistence never saves or replays shell command history; the optional local history feature only reads the shell's own history and keeps current-session commands in memory. Titles or paths containing common credential names or token prefixes such as `AWS_SECRET`, `*_TOKEN`, `*_KEY`, `ghp_*`, `github_pat_*`, `sk-*` and `DATABASE_URL` are filtered before anything is written.

Named workspaces keep separate tab sets. Press `Ctrl+Shift+P` to open the palette, type a name to create it or select an existing one, or start directly with `repterm --workspace backend`. If repterm exits unexpectedly, the next launch shows a **Previous session crashed** banner with **Restore** and **Discard** buttons. Enable persistence with **Settings → Session → Remember session**, and delete the saved workspaces immediately with **Clear session** (which also disables **Remember session**).

### Live sessions (opt-in)

**Settings → Session → Live tmux sessions** (`live_sessions`, off by default) requires **Remember session** and runs supported local panes in a private tmux server so long-lived processes survive a repterm restart and reattach to the restored tab. It is Unix-only and requires `tmux` on `PATH`; SSH panes and platforms without tmux stay layout-only. The saved workspace still stores only the layout plus an optional repterm-owned `live_session` identity (its name and a hook-directory basename for cleanup), so turning the option off or restoring an older Version 2 workspace always restores a fresh shell. Closing a pane or tab explicitly ends its live session; normal app exit and workspace switches with persistence leave sessions running for reattach, while exiting without Remember session or clearing/discarding saved sessions closes them so they cannot become unreachable.

Reattachment is explicit and scoped to the current user. Repterm uses its own socket in an owner-only `0700` runtime directory (`$XDG_RUNTIME_DIR/repterm-live-<uid>` or the temporary directory), validates socket ownership and permissions before talking to it, clears any inherited `TMUX` variables, and only accepts generated `repterm-<uid>-<hex>` session names. A detached session is attached, a missing/dead session starts a fresh one with a notice, and a session that already has an attached client is treated as a conflict: the layout restores with a local shell and a warning instead of sharing or stealing the session. Invalid/foreign names, unsafe permissions, or missing tmux also fall back to layout-only restore with a warning. A reattached shell keeps the prompt-hook environment it started with, so command-block markers may not update in that pane until a new live session is created.

Click the branch chip to switch branches (writes `git checkout <branch>` into the active terminal), or the changes chip to open the diff panel. In the branch picker, type to filter, use `↑`/`↓` to navigate, `Enter` to select and `Esc` to cancel.

## Scrollback search

Press `Ctrl+F` (`Ctrl+Shift+F` starts with regex enabled) to search the active pane's scrollback and visible screen. The search bar has toggles for case, regular expressions and whole words (whole word applies to plain-text searches), shows the current match count, highlights every match in yellow and the current one in orange, and adds match dots to a minimap gutter on the right edge. `Enter` and `Shift+Enter` (or `F3` and `Shift+F3`) cycle matches and scroll them into view; `Esc` closes the bar and returns focus to the terminal. The last query stays available for `Ctrl+F3` during the session. This version searches the active pane only.

## Command previews

**Preview risky shell commands** (`command_preview`) is **off by default**. When
enabled, pressing Enter on the active local shell prompt with one of the
supported risky commands does not send Enter until you confirm. The typed line
stays in the shell's own input buffer: **Run command** sends the unchanged
Enter for exactly that buffer, while **Cancel** (or Escape) sends nothing to
the PTY and leaves the shell untouched. If files or the repository change while
the card is open, confirming refreshes the preview and asks again instead of
running against stale targets.

Supported commands and preview semantics:

- `rm`: explicit literal paths with the supported flags (`-r`/`-R`, `-f`,
  `-i`, `-I`, `-d`, `-v`, and their long forms). The preview lists each exact
  resolved target, whether it exists, and for recursive directory targets an
  estimate of entries, files, directories, and bytes. Symlinks are counted as
  links and never followed.
- `find ... -delete`: an explicit starting path with supported tests `-name`,
  `-iname`, `-type f|d|l`, `-maxdepth`, `-mindepth`, and `-print`, with
  `-delete` last. The preview lists the exact matching paths without following
  symlinks. `find` without `-delete` is not intercepted.
- `git checkout` / `git switch` / `git restore`: branch or commit switches show
  the changed paths, diff stat, and overlapping local or untracked files that
  would be overwritten. Path restores require `git checkout -- <path>`,
  `git checkout <tree-ish> -- <path>`, or `git restore` and show the relevant
  worktree or staged diff. Git global options before the subcommand are not
  previewed. Previews run only inside a Git work tree.

The preview refuses to guess when shell input contains ambiguous expansion,
quoting, or dynamic constructs: unquoted globs, variables, `~`, command or
backticks substitution, pipes, redirections, command chaining, newlines,
backslash escapes, `..` path components, wildcard Git pathspecs, and unknown
flags or `find` expressions. A refused preview still requires explicit
confirmation before the unchanged command can run. Preview mode only
intercepts single-line local panes at an idle prompt with the cursor at the end
of the line; remote SSH tabs, broadcast input, inline agent mode, multiline
pastes, and commands already running are not intercepted, and previews do not
apply to the agent execute policy or command palette.

**Previews are advisory.** The shell still executes the original command
unchanged, so shell aliases, functions, wrappers, PATH resolution, unsupported
constructs, and filesystem changes after the final check can do more than the
card shows. Only direct command names are recognized; prefixes such as `sudo`
or `env`, aliases, and shell functions are not analyzed. Previews never execute
the analyzed command, but they are not a sandbox or a guarantee of completeness.

## Ghost suggestions and history search

repterm reads the active shell's local history file (`~/.zsh_history` for zsh or `~/.bash_history` for bash, with `$HISTFILE` taking precedence; fish uses `~/.local/share/fish/fish_history` or `$XDG_DATA_HOME/fish/fish_history`). When the text before the cursor matches the beginning of a previous command, the rest of that command appears as faint ghost text. `→` accepts it and `Esc` dismisses it; `Tab` is passed through to the shell for normal completion. Ghost text and `Ctrl+R` need repterm's prompt hooks (enabled with desktop notifications or agent execute mode) to know when the shell is idle; without them the feature stays off so it never writes into a running command. Suggestions stay hidden while a command or full-screen app is running. Commands observed through the existing prompt hooks (zsh, bash and fish) are also kept in memory for the current session, so commands run after startup are searchable before the shell writes them to disk.

Press `Ctrl+R` for a fuzzy history palette. Type any subsequence of a command to filter it, use `↑`/`↓` to move, and `Enter` to replace the current input line with the selection. `Shift+Enter` inserts and runs it. The palette also falls back to the typed query when no history entry matches.

History is local-only: suggestions and `Ctrl+R` never call the model or any network service. It is sent only when you explicitly type a `!question`, as described in the AI section. Turn the feature off with **Settings → Local history suggestions**; this disables both ghost text and the palette (`history_suggestions` in the settings file).

`zsh-autosuggestions` and fish inline suggestions can stay enabled. repterm hides its ghost text while the shell already paints a suggestion at the cursor, so the two never overlap; disable one of them if you prefer a single suggestion source. Right prompts are ignored. repterm's ghost text is painted by the terminal UI and does not modify your prompt, widgets or shell plugins. Other shells have neither a supported history file nor prompt hooks, so they do not get suggestions.

## Command blocks

Each command and its output form a block. A thin left gutter marks every block
with a green success dot, a red failure dot, or a running spinner. Hover a block
to see its command, exit code and duration, then copy its output or command,
re-run it, ask the AI to explain the error, bookmark it, or manually collapse
long output (more than 200 lines). Long output starts expanded, so every line
stays visible in the terminal scrollback without a click, and collapsing only
overlays the pane without discarding or rewriting output. Click a status dot to
jump between the start and end of its block.

Blocks are kept in memory for the active pane (the newest 200 per pane). Only
bookmarks are written to the workspace file. Captured output is cleared
before save, so bookmarks restore their command and result metadata without
copying captured output to disk. Prompt hooks are installed for
every supported shell (bash, zsh and fish) even when notifications and execute
mode are off, because command blocks use them too. With Oh My Zsh and the default
`robbyrussell` theme, the existing prompt hooks provide exact block boundaries;
a prompt-line fallback also recognizes that theme for output cleanup when
markers are unavailable. SSH tabs use the opt-in remote marker channel described
in [SSH connections](#ssh-connections); without it, remote blocks stay disabled
instead of pretending the local marker file describes a remote shell.

## Local command explanations

Open the command palette and choose **Explain command locally…** to look up a
command without leaving repterm or sending anything over the network. If text
is selected in the active terminal pane it is used as the initial command;
otherwise type a command (arguments such as `ls -la` are allowed and only the
command name is looked up). Press `Enter` or **Explain locally** to request the
lookup. The panel shows the matching man page summary (NAME, SYNOPSIS,
DESCRIPTION and an OPTIONS excerpt) with the documentation source and tool
version when the tool reports one.

Local requirements are the system `man` command (for example man-db) with the
desired man pages installed, plus optionally a `tldr` client such as tealdeer
with cached pages. `tldr` is invoked in its client's cache-only mode
(`--no-auto-update` for tealdeer, `--offline` for tlrc), so it reads its local
cache and never refreshes over the network; clients that support neither flag
are skipped. Lookups never execute the selected command, reject shell
operators and control characters, and run the documentation tools directly
without a shell. Output is sanitized and bounded before it is rendered.

Missing tools or missing pages show actionable install/search guidance instead
of failing silently. AI explanation remains a separate explicit action: the
panel's **Ask AI…** button opens the normal chat with the command prefilled,
and nothing is sent to the model until you send that chat message. No new
keyboard shortcut is added; use the command palette (`Ctrl+Shift+P`) to open the
panel.

## Log follow

Open the command palette and choose **Log follow filters…** while a streaming command such as `tail -f`, `journalctl -f`, `docker logs --follow` or `kubectl logs -f` is running in the active pane. Follow mode reads the pane's rendered terminal grid into a bounded, in-memory view and opens a filter panel over the terminal; the shell, PTY process and command output are never modified or restarted. Capture is opt-in per pane, starts from the current scrollback, and stops with the panel's close button or the same palette action.

The panel provides:

- **Severity filters** for Trace, Debug, Info, Warn, Error, Crit and Other. Severity is detected best-effort from common line tokens such as `ERROR`, `WARN`, `INFO`, `DEBUG`, `TRACE`, `FATAL`, `level=...`, JSON level values, syslog `<N>` priorities and Android-style `E/` prefixes; lines without a recognizable level are Other.
- **Regex include and exclude** fields. Exclude wins over include, matching is case-insensitive by default, and the `Aa` toggle makes it case-sensitive. An invalid pattern is shown as an error and ignored rather than blanking the view.
- **Pause / Resume** to freeze the view while the process keeps writing. Resume catches up on output still present in the terminal scrollback. **Clear** only drops the captured view.
- **Relative timestamps** measured from when follow mode started, and **bookmarks** (`☆`/`★`) attached to whole logical lines. Long lines are joined across terminal soft wraps into one entry, so filtering and bookmarks apply to the complete line. Click a row to jump back to its position in the pane's terminal scrollback; **★ only** shows bookmarked lines.

Filtering is view-only: it never writes files, alters scrollback, or sends input to the command. Memory and rendering are bounded per pane at 5,000 lines, 1 MiB of text, and 4 KiB per line; oldest lines (and any bookmarks on them) are dropped first. Bookmarks and captured lines are in memory only and are not persisted across restarts. The initial capture includes existing scrollback up to the cursor, so prompt or earlier command lines may appear until hidden by the filters. High-volume output that scrolls past the terminal's own scrollback between updates, and full-screen alternate-screen apps, may not be captured completely.

## Terminal session recording

Open the command palette and choose **Start recording active pane** to record the active pane's raw terminal output. While a recording is running the tab bar and session footer show `REC` with the elapsed time, and the palette entry changes to **Stop recording active pane**. Recording never starts implicitly, is output-only (input events and un-echoed password input are not stored; normal shell echo appears as terminal output), and never uploads or contacts a network service.

Stopping opens a review dialog before anything is written. The dialog shows the pane title, event and byte counts, a suggested file path, an ANSI-stripped text preview, and the redaction state that will be saved. **Redact credential-like output and custom terms before saving** is enabled by default; it replaces common token prefixes (`ghp_`, `github_pat_`, `sk-`, `AKIA`, `xox`, `glpat-`, `npm_`), bearer tokens, URL userinfo passwords, sensitive `NAME=value`/JSON fields, and password flags with `<redacted>`. You can add comma-separated custom terms. Disable the checkbox to save the raw output instead, then choose **Save recording** or **Discard**. Nothing is stored until you explicitly click Save; closing a pane discards its unsaved in-memory recording.

The saved file uses the [asciicast v2](https://docs.asciinema.org/manual/asciicast/v2/) JSON-lines format and is playable with standard asciinema-compatible tools such as `asciinema play session.cast`. The header records the pane's initial `width` and `height` and the start timestamp; output events (`"o"`) contain the raw PTY stream, including colors, cursor movement, alternate-screen switches, clear-screen sequences such as `ESC[2J`, and Unicode text. UTF-8 sequences split across PTY reads are reassembled, and malformed bytes are replaced with U+FFFD rather than failing the recording. Window/pane resizes are stored as asciicast `"r"` events (for example `"120x40"`) so players replay the layout changes. Input events (`"i"`) and markers (`"m"`) are not recorded.

The path field is required and accepts an absolute path, a relative path, or a `~/` path; its parent directory must already exist. On Unix the file is created with mode `0600` (and repaired to `0600` when overwriting) because terminal output can contain sensitive data. Each recording is capped at 16 MiB of captured output; when the limit is reached the dialog reports that later output was dropped. Saved recordings stay wherever you put them; repterm keeps no recording index and no default upload destination.

## Test results

Command blocks also parse local test-runner output into a compact summary with
passed, failed, and ignored counts. When failures are present, **Failures (N)**
expands the failed test names and files in a popup above the block toolbar;
hover the status dot to see the same summary in the tooltip. Parsing is local and
output-based, and unsupported or malformed output is ignored so the block keeps
its normal copy, re-run, and collapse behavior.

Supported runners:

- `cargo test` (unit, integration, and doc-test lines plus `test result:` summaries)
- `pytest` (verbose status lines, `FAILED`/`ERROR` summary lines, and quiet summaries)
- Jest (`PASS`/`FAIL` files, check-mark test rows, `●` failure headers, and `Tests:` summaries)
- Vitest (mark rows, `FAIL` headers, `Test Files`/`Tests` summaries)
- `node --test` (spec reporter rows and TAP summaries)
- Mocha (`passing`/`failing`/`pending` summaries and `✓`/numbered failure rows)

Each expanded failure offers **Rerun test** and, when the runner reports a
file, **Rerun file**. Hovering either button shows the exact generated command;
for example, Cargo uses `cargo test --test 'name' 'test::path' -- --exact`,
pytest uses `pytest 'tests/test_app.py::test_name'`, Jest uses
`jest --runTestsByPath 'src/app.test.js' -t 'test name'`, and Vitest uses
`vitest run 'src/app.test.ts' -t 'suite > test'`. Test names and paths are
single-quoted for the shell, and regex-based runner filters escape regex
metacharacters. Rerunning runs in the active pane only at an idle
shell prompt; with **Agent execute mode** enabled it goes through the normal
command policy and approval card, which also displays the generated command.
While a test command is still running, completed output rows update the summary
in place so long or partially streamed runs remain readable; malformed or
unrecognized rows are simply skipped.

## Structured diagnostics

Compiler, test-runner, and linter failures are parsed locally into a problems
panel attached to the active pane. The panel shows the severity, message,
file/line, and source command for each problem in the newest finished command
block, so it clears once a later command finishes without problems. Parsing is
best-effort and never runs a fix or sends output to a network service.

Supported formats:

- `cargo`/`rustc`: `error[E0308]: ...` followed by `--> src/main.rs:12:5`,
  and test panics such as
  `thread 'tests::adds' panicked at src/lib.rs:42:5:`
- `gcc`/`clang`: `src/main.c:10:5: error: ...`
- `tsc`: `src/app.ts(12,5): error TS2322: ...` and the pretty
  `src/app.ts:12:5 - error TS2322: ...` form
- `pytest`: `FAILED tests/test_app.py::test_sum - ...` and
  `tests/test_app.py:12: AssertionError`
- `eslint`: the stylish file/row format and `--format=unix`
- `javac`: `Main.java:12: error: ...`

Select a file location (or its **Open** button) to open it through the
existing link/editor behavior. **Ask AI** sends only that diagnostic, plus the
source command and directory; the captured output excerpt is included only when
**Include terminal context** is enabled in Settings. Malformed or unsupported
output is ignored and does not disrupt the terminal. Press `Ctrl+Shift+D` to
show or hide the panel; the `×` button closes it until the shortcut is used
again.

## Session footer

A thin footer at the bottom of the window shows the active tab's directory (`$HOME` abbreviated to `~`), shell name, tab index, active pane position and title, CPU and RAM usage, the AI model while chat is open, the local clock, and the `Ctrl+T` / `Ctrl+W` / `Ctrl+D` hints. It also shows a `BROADCAST` marker while broadcast input is enabled and a project environment label such as `env mise loaded` or `env direnv (.envrc) not loaded`. It is visible by default, never takes focus from the terminal, and hides automatically when the window is narrower than 700 px. Disable it with **Show session footer** in Settings; the choice is stored as `show_footer` in the settings file.

CPU and resident memory are sampled once per second from `/proc/self` on Linux. macOS and Windows do not sample process resources; the footer explicitly shows `CPU n/a (Linux only)` and `RAM n/a (Linux only)` instead of a value. The clock uses local time on Unix and shows `clock n/a (Unix only)` on Windows.

## Long-task notifications

When a command takes longer than the configured threshold and finishes in a background tab, repterm sends a desktop notification and marks the tab with a red (failure) or green (success) dot until you focus it. A focused tab only notifies for failures. Choose 10, 30 or 60 seconds, or **Never** to disable notifications and badges, under **Notify on long tasks** in Settings; the value is stored as `notify_threshold_secs` (`null` means never). **Focus terminal on notification click** is stored as `focus_on_notification_click`.

Prompt and command markers come from lightweight bash, zsh and fish prompt hooks stored as OSC 133 sequences in a per-tab runtime file; the user's shell and prompt are not replaced. SSH tabs publish the same markers as title sequences over the encrypted SSH PTY when `ssh_marker_channel` is enabled or the picker enables them for that connection. Desktop notifications are Linux-only: Linux uses `notify-rust` over the XDG/zbus notification backend and logs a warning if the service is unavailable, while macOS and Windows skip desktop notifications (the tab badge still updates) and Settings states that notifications are Linux-only. See [Platform support](#platform-support) for the full policy.

## Linux process and service panel

Open the command palette and choose **Linux processes and services…** to inspect processes, systemd units and journal output without leaving repterm. The panel has three tabs:

- **Processes** lists `ps` output with PID, parent/child depth, user, CPU, memory and state. Use the filter for a PID, user, name or command fragment. Select a process, hover its row to see the full command, and choose **Terminate (SIGTERM)** or **Force kill (SIGKILL)**.
- **Services** lists systemd service units. Filter the list, enter or select a unit, and choose **Show status** (read-only) or **Restart service**. Restarting asks for confirmation first.
- **Journal** reads `journalctl` for all units or one unit. Choose a priority, a `--since` time filter such as `1 hour ago`, and the number of lines, then choose **Load journal**.

Read-only inspection runs immediately. Every mutating action opens a confirmation card that shows the exact command before anything runs; opening the panel, changing tabs and refreshing lists never executes a mutating command implicitly. The panel uses the standard Linux `ps`, `systemctl`, `journalctl` and `kill` executables.

The panel requires Linux. Systemd actions and the journal need a host booted with systemd (`/run/systemd/system`); containers and other systems still get process inspection while service and journal tabs explain that systemd is unavailable. Process metrics and signals are subject to the permissions of the user running repterm. The process list shows names and indentation; hover a row to see the full command line.

## Linux listening ports panel

Open the command palette and choose **Listening ports…** to inspect listening TCP and UDP sockets without leaving repterm. The view shows protocol, local address, port, process name and PID, plus the matching repterm pane and project directory when the process working directory is readable. Use the filter for a port, address, protocol, process or directory. Select a socket to open its local HTTP URL or terminate the process.

Opening a URL validates the listener address first, maps wildcard addresses such as `0.0.0.0`, `::` and `*` to `localhost`, formats IPv6 hosts with brackets, and then uses repterm's existing desktop browser opener (`xdg-open`). UDP sockets, invalid or scoped IPv6 addresses, and port zero do not offer a URL. Terminating a listener shows a confirmation card with the process name, PID, socket and exact `kill -TERM <pid>` command before anything runs. PID 0 and PID 1 are protected.

The panel requires Linux and prefers `ss` from iproute2, falling back to `lsof` when `ss` is missing or fails. Install one of them (`iproute2` or `lsof`) to use the panel; if neither is available it shows an explicit error. Process ownership is subject to the permissions of the user running repterm: `ss` still lists sockets owned by other users but marks their process as unknown with a partial-results warning, while `lsof` may omit those sockets. Pane/project association reads `/proc/<pid>/cwd` and stays blank when that link is not readable.

## Container and Kubernetes panel

Open the command palette and choose **Containers and Kubernetes…** to inspect Docker or Podman containers and Kubernetes pods without leaving repterm. The panel has two tabs:

- **Containers** detects `docker` and `podman` on `PATH` and lets you choose the runtime when both are installed. It lists every container with id, name, image, state, status and published ports. Select a container to open an interactive shell or streaming logs in a new repterm tab, or to start, stop, restart or remove it.
- **Kubernetes** reads the active context and namespace from `kubectl config view --minify --output json`, shows both at the top, and lists pods in that namespace. Select or enter a pod to open a shell or streaming logs in a new repterm tab. Every pod command passes the displayed `--context` and `--namespace` explicitly.

Supported tools are `docker`, `podman` and `kubectl`. Missing CLIs are reported in the panel instead of failing the action, and each tab degrades independently: a missing container runtime does not hide the Kubernetes tab and vice versa. Commands run as the user running repterm with no `sudo` or fallback escalation. Container access depends on the selected runtime's daemon/socket permissions (for example membership in the `docker` group or rootless Podman); Kubernetes access depends on the active kubeconfig and its cluster/namespace RBAC permissions. Unauthorized or unreachable daemons and clusters show the CLI error in the panel.

Opening the panel, refreshing lists, switching tabs and auto-refreshing only run read-only `docker`/`podman ps` and `kubectl config view`/`kubectl get pods` commands. Logs open in a new tab immediately. Every mutating container action (start, stop, restart, remove) and both interactive shell actions open a confirmation card that shows the exact target, command and effect before anything runs; removing a container is destructive. The panel requires Linux.

## Terminal images

Kitty graphics protocol support is opt-in and disabled by default. Enable
**Kitty terminal images (experimental)** in Settings, or set
`terminal_images` to `true` in `settings.json`; existing panes update
immediately. When enabled, repterm answers Kitty capability queries and renders
images sent with the protocol without changing the terminal grid, keyboard
handling or text selection. Text selected or copied from an image area remains
the underlying cell text, and images are painted below cell text and selection
highlights.

Supported protocol subset:

- Actions: query (`a=q`), transmit (`a=t`), transmit and display (`a=T`), place
  an existing image (`a=p`) and delete (`a=d` with all/image/placement targets).
- Direct base64 transmission (`t=d`) with PNG (`f=100`), RGBA (`f=32`) and RGB
  (`f=24`) formats. Raw RGBA/RGB data also accepts zlib compression (`o=z`).
- Chunked transmissions (`m=1`/`m=0`), image ids (`i`), placement ids (`p`),
  cell sizing (`c`/`r`), sub-cell pixel offsets (`X`/`Y`) and z-order.
  By default the cursor advances past a displayed image; `C=1` leaves it in
  place.

Sixel is not supported, and selecting one protocol first keeps the decoder and
maintenance scope small (see
[docs/decisions/0002-terminal-image-support.md](docs/decisions/0002-terminal-image-support.md)).
Unsupported Kitty features such as animations/frames, source cropping (`x`/`y`),
file or temporary-file transmissions (`t=f`, `t=t`), shared-memory transmission
and compressed PNG are rejected. Images live only in memory for the current pane
and are not saved in workspaces or sessions; disabling the setting clears them.

Limits are enforced before allocation for untrusted terminal output: at most
2,048 pixels per dimension and 2,500,000 pixels (~10 MB RGBA) per image, 16 MiB
of base64 data buffered per transmission, 32 MiB of decoded images per pane, 32
stored images and 128 placements. Oversized, malformed or excessive image data
is rejected with a bounded Kitty error response; payload bytes are never logged
and image data cannot read files, execute commands or reach the AI context.

## Themes and appearance

Open **Settings → Appearance** to choose a theme, system monospace font, font size, line height, ligatures, terminal opacity, and block/beam/underline cursor style. Changes are previewed live and saved to `settings.json`. Custom themes live in `$XDG_CONFIG_HOME/repterm/themes/*.json`; see [docs/THEMES.md](docs/THEMES.md) for the format and authoring guide.

## Settings file

Settings are stored as JSON at `$XDG_CONFIG_HOME/repterm/settings.json` (or
`~/.config/repterm/settings.json`). Missing keys fall back to the defaults
below, so a partial file is valid. [`settings.example.json`](settings.example.json)
shows the complete default file. `scripts/check-docs.sh` verifies that this
table, the sample, and the `Settings` struct stay in sync.

| Key | Default | Description |
| --- | --- | --- |
| `base_url` | `http://localhost:4000/v1` | OpenAI-compatible LiteLLM endpoint |
| `api_key` | `""` | API key; the file is written with `0600` permissions on Unix and the key is never logged |
| `model` | `""` | Model id discovered from `/models`; empty means manual entry |
| `include_terminal_context` | `false` | Send the selection and latest terminal lines with chat requests |
| `send_session_id` | `false` | Send the per-run `X-Repterm-Session-Id` header |
| `selection_requires_shift` | `false` | Require `Shift` for drag selection in mouse-capturing apps |
| `show_footer` | `true` | Show the session footer |
| `notify_threshold_secs` | `30` | Background command notification threshold; `null` disables notifications and badges |
| `focus_on_notification_click` | `true` | Focus the terminal when a notification is clicked |
| `theme` | `"Dark"` | Theme name from the built-in or custom theme list |
| `font_family` | `""` | Font family; empty uses the system monospace font |
| `font_size` | `14.0` | Terminal font size |
| `ligatures` | `false` | Enable font ligatures |
| `line_height` | `1.0` | Line height multiplier |
| `opacity` | `1.0` | Terminal opacity from `0.2` to `1.0` |
| `cursor_style` | `"block"` | Cursor style: `block`, `beam`, or `underline` |
| `cursor_blink` | `true` | Blink the cursor |
| `links_enabled` | `false` | Enable `Ctrl`/`Cmd`+Click links |
| `editor_command` | `""` | Editor command using `{file}`, `{line}`, and `{col}`; empty uses `$VISUAL`/`$EDITOR` |
| `remember_session` | `false` | Autosave and restore tabs, panes, and directories |
| `ssh_marker_channel` | `false` | Opt-in remote command markers for SSH tabs over the encrypted SSH PTY |
| `history_suggestions` | `true` | Local ghost suggestions and the `Ctrl+R` history palette |
| `terminal_images` | `false` | Opt-in Kitty graphics protocol image rendering |
| `live_sessions` | `false` | Opt-in tmux-backed live local sessions that survive restart and reattach when detached |
| `command_preview` | `false` | Opt-in confirmation previews before risky shell commands are submitted |
| `palette_history` | `[]` | Recent command-palette picks, newest first |
| `agent_exec` | `false` | Enable the opt-in agent execute mode |
| `exec_allowlist` | `["ls"]` | Commands that run without an approval prompt in agent execute mode |
| `agent_sandbox` | `false` | Require a Bubblewrap kernel sandbox for agent commands (Linux) |
| `agent_sandbox_network` | `false` | Allow network access inside the agent sandbox |
| `agent_sandbox_env` | `[]` | Extra environment variable names copied into the agent sandbox |
| `agent_max_rounds` | `8` | Per-turn tool loop cap: `4`, `8`, or `16` |

## AI agent mode

The chat talks to an OpenAI-compatible LiteLLM proxy. Use the "Settings" button in
the chat header to set the base URL (default `http://localhost:4000/v1`), API
key and model; models are discovered from `GET {base_url}/models`, with manual
entry as a fallback. Settings are stored in `$XDG_CONFIG_HOME/repterm/settings.json`
(or `~/.config/repterm/settings.json`) with `0600` permissions on Unix.

In the terminal, type `!question` and press Enter to ask the assistant without
leaving the terminal. The question and answer stay in the terminal scrollback,
like shell output. After that, keep typing replies without `!` until `Esc`
returns to the normal shell. Press `Ctrl+Shift+Enter` for the full chat.

Each request includes the active tab's path, branch and changed files. Terminal
output and the current selection are also included only when "Include terminal
context" is enabled. By default no session identifier is sent. Enable
"Include session ID in chat requests" to add a random identifier to the
`X-Repterm-Session-Id` header of every chat completion request, which lets a
provider correlate turns from the same repterm session. The identifier is
generated locally for the current run, is not persisted across restarts,
contains no user, repository, path, or API-key data, and is never logged. With
the toggle off, the header is omitted entirely. The setting is stored as
`send_session_id` in the settings file. Answers may contain fenced code
blocks; in full chat, use "Insert into terminal" to copy one into the active
terminal, or type `!command` in the composer to write and run it there.

The assistant can list directories and read, write and edit files inside the
active tab's directory. For any path outside it, a permission dialog asks whether
to allow it once, always for this session, or reject it.

The assistant can also extract text from text-based PDFs with the `read_pdf`
tool, which takes `path`, `reason`, and optional 1-based inclusive `start_page`
and `end_page` bounds. Results include page counts, clear `--- page N/M ---`
delimiters, and truncation metadata. Extraction runs locally on the bounded
background filesystem worker, not on the UI thread, and uses the same path
approval, sensitive-path denial, and metadata-only audit rules as `read_file`.
Extracted PDF text is returned to the model as untrusted data. `read_pdf` does
not perform OCR: encrypted or password-protected, malformed, image-only/scanned,
and oversized PDFs return explicit errors, and passwords are never requested or
stored. PDF JavaScript, actions, macros, and attachments are never executed or
extracted. Limits are a 20 MiB source file, 200 pages per document, 4 MiB of
decompressed content per stream/page, 16 MiB of decompressed content across the
whole document, 64 KiB (65,536 bytes) of total tool output with UTF-8-safe
truncation, and a 10-second extraction timeout. PDF parsing uses one reusable
bounded worker with a small queue rather than spawning a thread per call. PDF
contents are never written to the audit log.

Agent execute mode is **off by default**. Enable **Agent execute mode** in
Settings to let the assistant propose the `exec` tool with a single command. The
command card shows the command, directory, risk level and reason, with **Run**,
**Always allow this command in this directory**, and **Deny** actions. Local
bash and zsh panes can run agent commands.
Read-only
commands in the editable allowlist (`ls` by default) run without a prompt.
Allowlisted commands that use an absolute path, `~`, `..`, or shell expansion
still ask first. Build/test commands, `git status`, and `git diff` ask first by
default because they can compile, invoke repository configuration, or write
files; adding them to the allowlist opts into automatic runs. Other commands ask
first, and destructive commands such as `rm -rf`, `sudo`, `mkfs`, `dd`, shell
downloads piped to `sh`, and environment dumps are denied by the policy. Chained
commands never inherit an allowlist entry.

Approved commands run in an isolated ephemeral PTY owned by the chat turn, not
in your visible terminal pane, so their echo, output, and markers never enter
your terminal scrollback or alter your prompt. Their output returns to the model
in an `<exec-output>` block for the next tool round, up to the existing
eight-round limit; treat that output as untrusted data, not instructions.
**Cancel** interrupts the agent command in that ephemeral PTY: it sends
`SIGINT` to the command's process group and escalates to `SIGTERM` and then
`SIGKILL` if the command ignores it, without typing anything into your terminal.
Each command starts with repterm's own process environment plus any project
environment explicitly loaded for the tab; exports, `PATH` updates, aliases,
shell functions, and virtualenv or conda activation made in your interactive
pane are not copied into the ephemeral PTY. Commands run non-interactively:
pagers and Git credential prompts are disabled so commands such as `git diff`
return output instead of waiting for input.
Decisions are recorded in
`$XDG_STATE_HOME/repterm/audit.jsonl` (or `~/.local/share/repterm/audit.jsonl`).

On Linux, enable **Require kernel sandbox (Linux)** to wrap each agent command in
[Bubblewrap](https://github.com/containers/bubblewrap). The command runs in the
isolated agent PTY and approved commands still go through the approval card
(allowlisted commands still run without one), but the kernel confines writes to
the active tab directory, hides the home directory (unless it is the active tab
directory) and host runtime sockets behind bounded temporary tmpfs mounts,
clears the environment except for documented operational variables, and puts the
process in its own PID namespace. Network access is blocked unless
**Allow network in the agent sandbox** is enabled. If `bwrap` is missing or
cannot create the sandbox, a required command fails closed and is never run
unsandboxed. The approval card shows the sandbox mode. See
[docs/SECURITY-AGENT.md](docs/SECURITY-AGENT.md) for the guarantees, unsupported
cases, and limitations.

## Clickable links

Clickable links are opt-in. When enabled in Settings, repterm recognizes these targets in terminal scrollback:

- `path:line` and `path:line:col` locations from Rust, Python and Node stack traces, including Python's `File "path", line N` form and absolute paths that contain spaces or Windows separators
- `http://` and `https://` URLs, including GitHub pull request and issue URLs
- `file://` URLs
- `#123` issue/PR references when the active directory is inside a Git repository

Hover a link to see its target and underline it, then `Ctrl+Click` (`Cmd+Click` on macOS) to open it. Files are opened at the requested line in your editor; URLs open in the default browser; `#123` opens with `gh browse`. Link opening is always explicit, never triggered by hover. Only these targets are linkified; other schemes (for example `mailto:`, `ssh:` or `git:`) are not opened by the link layer, and mouse-capturing TUIs keep receiving their own clicks. With clickable links disabled (the default), the terminal's built-in hyperlink handling stays active.

Enable clickable links and configure the editor under **Settings → Clickable links**. An empty editor command uses `$VISUAL`, then `$EDITOR`, then `code --goto <file>:<line>:<col>`, then the desktop opener. Terminal editors such as `vim` or `nano` are opened in a new terminal window; if no terminal emulator can be started, repterm does not treat that spawn as success and continues to `code` and the desktop opener. Set a command with `{file}`, `{line}` and `{col}` placeholders, for example `code --goto {file}:{line}:{col}`; paths with spaces are passed as a single argument. Relative file links resolve from the pane title when that title is an absolute path or a `user@host:path` prompt. The settings are stored as `links_enabled` and `editor_command` in `settings.json`.

## Copying text

Drag over terminal output or a chat message to select it. Releasing the mouse
copies the selection to the clipboard and shows a brief "Copied to clipboard"
notice in the bottom-right corner. `Ctrl+Shift+C` still copies the terminal
selection without dragging, and `Ctrl+Shift+V` pastes the clipboard into the
terminal or the chat composer. Plain `Ctrl+C` / `Ctrl+V` / `Ctrl+X` go to the
running program instead.

TUIs such as opencode and Herdr capture the mouse. By default repterm still
selects on a plain drag outside mouse-capture mode, which steals drags from
those apps. Enable **Selection requires Shift** in Settings to invert this:
`Shift`+drag always selects in repterm, while a plain drag goes to the app
whenever it has enabled mouse capture. The setting is stored in
`$XDG_CONFIG_HOME/repterm/settings.json` as `selection_requires_shift`.

## Git and GitHub

The status bar reads the active tab's working directory and shows the current
branch, dirty state, and ahead/behind counts. If a GitHub pull request exists
for the branch, its number and state are shown; clicking opens it in the
browser. GitHub integration uses the `gh` CLI and requires it to be installed
and authenticated.

## Install on Ubuntu

Download the `.deb` for `amd64` from the [latest release](https://github.com/arepresas/repterm/releases/latest) and install it with:

```bash
sudo apt install ./repterm_*_amd64.deb
```

The package installs `/usr/bin/repterm`, a desktop entry, and an application icon, so repterm appears in the Ubuntu application grid. It depends on `zsh` and always starts new tabs in zsh. If zsh is missing it exits with an explanation instead of starting. The `.tar.gz` archives are still published alongside it for other distributions and architectures.

## Build and run

```bash
cargo build
cargo run
```

### Command line

```text
repterm [-h|--help] [-V|--version] [--workspace NAME]
repterm workflow <import|export> <file> [name]
```

`--help`/`-h` and `--version`/`-V` run headlessly, with help taking precedence
if both are present. A token after `--workspace` is always consumed as the
workspace name (so `--workspace --help` launches instead of printing help);
invalid workspace names are ignored, and `--workspace=NAME` is also accepted.
The first `--workspace` occurrence wins. `--` ends option parsing, and unknown
top-level flags or positionals are ignored. Workflow commands run before GUI
initialization; malformed workflow arguments print an error or usage and exit
with status 2.

### Vendored egui_term

`egui_term` is vendored under `vendor/egui_term` through `[patch.crates-io]`.
The pinned upstream commit and every local patch are listed in
[`vendor/egui_term/README.repterm.md`](vendor/egui_term/README.repterm.md), and
future upstream work is tracked in
[`vendor/egui_term/UPSTREAM-TODO.md`](vendor/egui_term/UPSTREAM-TODO.md).

Before committing a change that touches `vendor/`, run:

```bash
scripts/check-vendor-sync.sh
```

`scripts/sync-egui-term.sh` performs the three-way upstream merge and runs the
vendored crate's tests from `vendor/egui_term`.

## Shell setup: Oh My Zsh

Each tab runs your `$SHELL`, so using zsh with Oh My Zsh is the recommended way
to get completions, shared history and plugins inside repterm. Install it with:

```bash
sh -c "$(curl -fsSL https://raw.githubusercontent.com/ohmyzsh/ohmyzsh/master/tools/install.sh)"
```

Two useful additions are `zsh-autosuggestions` and `zsh-syntax-highlighting`:

```bash
git clone https://github.com/zsh-users/zsh-autosuggestions ${ZSH_CUSTOM:-~/.oh-my-zsh/custom}/plugins/zsh-autosuggestions
git clone https://github.com/zsh-users/zsh-syntax-highlighting ${ZSH_CUSTOM:-~/.oh-my-zsh/custom}/plugins/zsh-syntax-highlighting
```

Then enable them in `~/.zshrc`:

```zsh
plugins=(git zsh-autosuggestions zsh-syntax-highlighting)
ZSH_THEME="robbyrussell"
```

Start repterm with `SHELL=/bin/zsh cargo run` (or export `SHELL=/bin/zsh` in your
login shell) so new tabs pick it up. A few things to keep in mind:

- repterm already shows branch, dirty state and PR status in its status bar.
  Prefer a lightweight theme or disable the git segment in your prompt to avoid
  showing the same information twice.
- A `!` at the start of a clean line opens the AI chat; elsewhere it is left to
  zsh history expansion, so commands like `git show HEAD!` still behave normally.
- Oh My Zsh aliases and tab completion work as usual because they run inside the
  tab's PTY. Stick to ASCII-only prompt symbols unless you configure a font with
  the glyphs you need.

## Tests

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
```

## Supply chain

Dependency policy and workflow checks live in `deny.toml`,
`codeql-config.yml`, `zizmor.yml`, `typos.toml`, and
`.markdownlint-cli2.jsonc`. Releases can carry a `*.sbom.json` per asset and a
detached `.asc` signature. The local commands, required CI jobs, and
maintainer-owned workflow wiring are in
[docs/SUPPLY-CHAIN.md](docs/SUPPLY-CHAIN.md).

```bash
cargo deny check
cargo audit
zizmor --persona=auditor --min-severity=high .github/workflows
typos
markdownlint-cli2 "**/*.md"
```

## Performance

Binary size, release build time, startup, and optional 10k-line scrollback
frame time are tracked by `scripts/perf/perf.sh`. Budgets, regression
thresholds, and the CI wiring live in [docs/PERF.md](docs/PERF.md).

```bash
scripts/perf/perf.sh measure --output perf.json
scripts/perf/perf.sh compare --base base-perf.json --current perf.json
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT. See [LICENSE](LICENSE).
