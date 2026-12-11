# Workflows

Workflows are reusable command sequences stored next to repterm's settings.
They keep common project incantations such as `fmt → clippy → test` or
`push → gh pr create` in a git-friendly file instead of a pasted wiki page.

## Location

repterm reads workflows from:

```text
$XDG_CONFIG_HOME/repterm/workflows/
```

or, when `XDG_CONFIG_HOME` is unset:

```text
~/.config/repterm/workflows/
```

Files may use `.yaml`, `.yml` or `.json`. Open the palette
(`Ctrl+Shift+P`, or `Ctrl+K` at an empty prompt) and type `>` followed by the
workflow name.

## Format

```yaml
name: fix-ci
description: Format, lint and test the workspace
params:
  - name: branch
    description: Branch to push
    default: main
steps:
  - cmd: cargo fmt --all
    cwd: .
    confirm: false
  - cmd: cargo clippy --all-targets -- -D warnings
    cwd: .
    confirm: false
  - cmd: cargo test
    cwd: .
    confirm: false
```

Every workflow must have a `name` and at least one step. Names may contain
letters, digits, `-`, `_` and `.`.

| Field | Required | Meaning |
| --- | --- | --- |
| `name` | yes | Palette id and import/export name. |
| `description` | no | Short hint shown in the palette and preview. |
| `params` | no | List of parameter names or objects with `name`, `description` and `default`. |
| `steps` | yes | Ordered list of `cmd` steps. |
| `cmd` | yes | Single-line shell command. |
| `cwd` | no | Working directory. Defaults to `.`. `~` is expanded before the step runs. |
| `confirm` | no | Defaults to `true`. Steps must explicitly set `false` to take part in **Run all**. |

A step may also be a plain string when no `cwd` or `confirm` override is needed:

```yaml
steps:
  - cargo fmt --all
  - cargo test
```

Parameters are written as `{{name}}` in `cmd` or `cwd`. The preview collects
each missing value once and reuses it across every step. Values are
substituted verbatim, so quote data values in `cmd` or treat them as trusted
input:

```yaml
name: new-pr
description: Push the branch and open a pull request
params:
  - branch
steps:
  - cmd: git push -u origin '{{branch}}'
  - cmd: gh pr create --fill
```

When the assistant fills parameters for you (`!workflow new-pr`), it is asked
to read the current branch, `git status` and changed files and return only a
JSON object mapping parameter names to values. You can still edit the values
in the preview before running anything.

## Running a workflow

Opening a workflow only shows a preview. Nothing is executed automatically.

- **Insert** writes one rendered command into the active shell buffer without
  running it.
- **Insert all** (or `Enter` in the preview) writes every step as a single
  `&&`-joined shell line without running it.
- **Run** executes one step explicitly.
- **Run all** is enabled only when every step sets `confirm: false`, and still
  requires an explicit click.
- Actions require the active pane to be at an empty shell prompt. A busy
  shell or a partly typed command leaves the workflow open without writing to
  the PTY.

## Import and export

Export the whole library:

```bash
repterm workflow export workflows.yaml
```

Export one workflow by name:

```bash
repterm workflow export fix-ci.yaml fix-ci
# or
repterm workflow export fix-ci.yaml --name fix-ci
```

Import a single workflow or a pack:

```bash
repterm workflow import workflows.yaml
repterm workflow import workflows/rust.json
```

Import accepts a single mapping, a top-level list, or a `workflows:` list.
Export writes YAML unless the destination ends in `.json`. Round-tripping a
workflow preserves its name, description, parameters, steps, working
directories and confirmation flags.

The repository ships an example pack at
[`workflows/rust.json`](../workflows/rust.json):

```bash
repterm workflow import workflows/rust.json
```

## Safety

Workflow files are local configuration, not sandboxed scripts. Review a
workflow before importing it, especially steps that use absolute paths,
environment variables or destructive commands. repterm never runs a workflow
from opening the palette or preview, and `Run all` requires every step to opt
out of confirmation with `confirm: false`.
