# Agent security model

This document covers the AI chat's filesystem tools and the opt-in agent execute
mode. The goal is a useful local agent without giving a model an unattended root
shell.

## Trust boundaries

- **Active tab directory.** File reads and writes inside the canonicalized tab
  directory run without a dialog. Any path outside it, including `..`, absolute
  paths, and symlinks that escape the directory, needs explicit approval.
- **Approved commands only.** Agent execute mode is off by default. When it is
  on, the model can propose one `exec` command at a time, but the command only
  runs after the policy allows it or the user approves the card.
- **Visible PTY.** Commands run in the active tab's terminal as a normal
  foreground process. There is no hidden subshell and no separate privilege.
  Cancelling the turn sends Ctrl+C to that PTY process. A process that ignores
  SIGINT keeps running, so cancellation is best effort rather than a guarantee.
- **Model output is untrusted.** Repository files, terminal scrollback, and tool
  output may contain prompt-injection text. The system prompt tells the model to
  use the tools, but the application enforces the path policy and command gate;
  the model cannot grant itself permission.

## Command policy

The policy is evaluated on the complete raw command line.

| Decision | Behavior |
| --- | --- |
| Green | Read-only allowlist command; runs without a prompt. |
| Yellow | Shows the approval card with command, directory, risk, and reason. |
| Red | Always denied; the model receives an error and the command never runs. |

Default allowlist:

```text
ls
```

Cargo subcommands are deliberately not green by default: a repository-controlled
`.cargo/config.toml` alias can shadow an external subcommand such as `cargo fmt`
and execute project code. Build/test commands, `git status`, and `git diff` are
deliberately not green either: they can compile project code, invoke repository
configuration, or write arbitrary files through options such as `--output`. They
show the approval card instead unless the user adds them to the editable
allowlist.

The allowlist is editable under **Settings → Agent execute mode**. Matching is
word-boundary based, so `ls -la` is allowed but `make testing` does not match
`make test`. Allowlisted commands that contain an absolute path, `~`, a `..`
component, quotes, backslashes, or variable expansion prompt instead, so
`ls /` and `ls $HOME` cannot leave the active directory without a dialog.
Attached option arguments such as `grep -f/etc/passwd` are treated as absolute
paths and prompt too. Chained commands (`;`, `&&`, `||`, pipes, redirections,
command substitution, newlines) never inherit an allowlist entry; they prompt
unless they hit the denylist.

The denylist rejects recursive forced deletes, privilege escalation, filesystem
formatting, raw disk writes, machine shutdown, environment dumps, and downloads
piped directly into a shell. Examples include `rm -rf`, `sudo`, `mkfs`, `dd`,
`curl … | sh`, `env`, and `printenv`; path-qualified variants such as
`/usr/bin/sudo` and combined flags such as `rm -vrf` are rejected too.

## Approval and session scope

- **Run** approves only the displayed call.
- **Always allow this command in this directory** remembers the exact command
  text and canonicalized directory for the rest of the process session. It is
  not written to settings.
- **Deny** rejects the call and stops the rest of that tool round. Pressing
  Escape or clicking the backdrop also denies.

## Audit log

Every policy decision and approval is appended as one JSON line to
`$XDG_STATE_HOME/repterm/audit.jsonl`, falling back to
`~/.local/share/repterm/audit.jsonl`. Entries contain a timestamp, command,
directory, decision, and risk. A policy allowlist match is recorded as `allow`,
a command auto-run under a previous session grant ("always allow") is recorded
as `session-allow`, while a command run through the approval card is recorded
as `approve`, so an auditor can tell automatic runs from human-approved ones. The directory is
created with mode `0700` and the file with mode `0600` on Unix. Logging failures
never block the command or the chat.

## Execution output

The output between the command's begin and end markers is copied into the chat
as an `<exec-output>` block. It is still untrusted text: command output can
contain prompt-injection instructions from repository files, file names, or
network responses, so the model must treat it as data rather than instructions,
just like `<untrusted>` terminal context. Output is capped at 64 KiB per command
and a command that exceeds one hour is interrupted with Ctrl+C. A command is
only written when the shell is at an idle prompt, no keys have been typed since
the last `precmd` marker, and the recorded prompt line matches the cursor, so a
half-typed user command is never executed or overwritten; if a foreground
process is running, the model receives an error instead of injecting keystrokes
into it. The exec wrapper is enabled for bash and zsh only, although the OSC 133
prompt hooks are also installed for fish. Other shells, including fish, and
Windows report that exec is unsupported instead of injecting a script whose
completion cannot be tracked.

## Known limitations

- The policy is a string filter, not an operating-system sandbox. A model could
  disguise a destructive action in a command that does not match the denylist;
  the approval card is the final human gate. A symlink inside the active
  directory that points elsewhere is indistinguishable from a normal path to the
  lexical allowlist check, so keep automatic commands limited to paths you trust.
- Cancellation sends Ctrl+C only. A process that ignores SIGINT, or a child that
  detaches from the foreground group, can survive a cancelled turn or timeout.
- Commands run with the same user and environment as the terminal. Secrets
  present in that environment remain reachable by shell commands, which is why
  `env` and environment dumps are denied by default.
- The audit log records command text verbatim, so a user-approved command that
  contains a secret can leave that secret in the log.
- Files inside the active directory are trusted for reads; a malicious README or
  test fixture can still contain prompt-injection instructions.
