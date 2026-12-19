# Agent CI operations runbook

This runbook covers the GitHub-native automation around `agent-triage`,
`agent-repro`, `agent-perf`, `agent-todo`, `agent-review`, `agent-fix-review`,
`agent-docsync`, `agent-secfix`, and the flaky-test hunter: issue intake, repro gating,
performance budgets, status labels, timing metrics, commit titles, lock hygiene,
docs drift, security fixes, flaky quarantine, retriggering, and secret rotation.

Helper scripts live in [`scripts/agent/`](../scripts/agent/),
[`scripts/ci/`](../scripts/ci/), [`scripts/perf/`](../scripts/perf/),
[`scripts/repro/`](../scripts/repro/), and
[`scripts/check-docs.sh`](../scripts/check-docs.sh). They use the same `gh api`
and `jq` tooling as the workflows and do not require a local checkout of any
other service.

> **Scope note:** `agent-todo` rejects agent changes under `.github/`,
> `.env*`, `scripts/agent/`, `scripts/perf/`, `scripts/repro/`, `AGENTS.md`,
> and `commitlint.config.js`, so maintainers wire the helpers from the
> protected workflow YAML. The triage and repro helpers run with `GH_TOKEN`, so
> `scripts/agent/` and `scripts/repro/` sit in the same protected list and
> restore/clean paths as the other helpers. Helpers run with tokens in env, so
> the workflow restores tracked `scripts/agent/`, `scripts/perf/`, and
> `scripts/repro/` helpers from the pre-agent base SHA, removes untracked
> helpers with `git clean`, and fails closed when restore fails, to discard
> prompt-injected edits. The lock janitor requires `contents: write` because it
> deletes stale refs. Helper calls stay best-effort and never block an agent
> run.
>
> **`scripts/ci/` is not covered yet.** The check-run helper runs with
> `GH_TOKEN` and `checks: write`, so it needs the same trust model. Before any
> workflow calls it, the maintainer change must add `^scripts/ci/` to the
> protected-path regex in `agent-todo.yml` and add `scripts/ci/` to every
> restore and `git clean` list. Until that lands, keep the helper unwired and
> #111 open. The flaky helper in `scripts/ci/flaky.sh` is in the same protected
> directory and needs the same restore/clean treatment before `agent-flaky.yml`
> calls it.

## Labels

These labels mirror the issue status and make queue depth visible:

| Label | Applied when | Removed when |
| --- | --- | --- |
| `agent:in-progress` | A worker claims a Todo issue | The run fails, is skipped, or reaches review |
| `agent:in-review` | An agent PR is open | The PR is closed or merged |
| `agent:needs-info` | A repro attempt needs reporter details or is a duplicate | The repro is confirmed and the issue reaches Todo |
| `agent:repro-confirmed` | A repro attempt is `CONFIRMED` | The issue leaves `Todo`, or a later attempt is not confirmed |
| `agent:failed` | A run cannot resolve the issue | A later run claims it again |
| `agent:stuck` | A stale lock or blocked run needs attention | The issue is claimed or closed |
| `agent:triaged` | `agent-triage` classified a new or edited issue | A later `labels.sh` status transition replaces `agent:*` labels, or a maintainer removes it |
| `needs-info` | Triage found missing template fields | The reporter fills the checklist or a maintainer removes it |
| `duplicate` | Triage linked a duplicate candidate | A maintainer confirms the link or removes the label |
| `security` | Triage detected a RUSTSEC/GHSA report | The advisory is fixed or a maintainer removes the label |
| `area:*` | Triage inferred `area:tabs`, `area:git`, `area:llm`, `area:clipboard`, `area:shell`, `area:build`, or `area:other` | Triage replaces it on the next edit; a maintainer may correct it |
| `docs:drift` | A PR changes code without the matching README, sample settings, or security docs | A maintainer clears it after the check passes |
| `needs-human` | A secfix needs a migration, major bump, or unmaintained-crate replacement | A human lands the fix or closes the issue |

`agent:triaged`, `needs-info`, `duplicate`, `security`, and `area:*` are written
by `agent-triage`. The unprefixed `needs-info` label is the intake gate;
`agent:needs-info` remains the repro gate owned by `scripts/repro/repro.sh`.
The two labels can coexist when both gates are waiting.

`agent:in-progress` is cleared when a run fails or reaches review, and a
skipped run clears all `agent:*` labels. `agent:failed` and `agent:stuck` stay
until the issue is claimed again or closed. The issue status remains the
source of truth; labels are for dashboards and on-call triage.
`perf:regression` is a pull-request label applied by the perf tracker, not an
issue status label; it is removed when a later measurement is back under the
advisory threshold.

Create the labels once, then apply or replace them by state:

```bash
scripts/agent/labels.sh sync
scripts/agent/labels.sh apply 65 "In progress"
scripts/agent/labels.sh apply 65 "In review"
scripts/agent/labels.sh apply 65 failed
scripts/agent/labels.sh apply 65 stuck
scripts/agent/labels.sh remove 65
```

The script accepts issues and pull requests. `apply` removes the other
`agent:*` labels before adding the target, so an issue cannot be both
in-progress and in-review.

Wire it around the existing status transitions in the workflow bookkeeping
step, for example after `set_status "$ISSUE_NUMBER" "In progress"` and before
the branch is released.

## Issue triage

`scripts/agent/triage.sh` implements the intake gate tracked by #79. It is
designed to run on `issues.opened` and `issues.edited`, classify the report,
apply labels, and post one comment. It never sets `Todo` and never closes an
issue. The helper also ships
[`scripts/agent/triage-prompt.md`](../scripts/agent/triage-prompt.md) for the
read-only OpenCode agent. The helper, prompt, and tests land first; #79 stays
open until the maintainer-owned workflow below is active. Once active, it runs
on every opened or edited issue: a misclassification can replace the `area:*`
label and post one comment on any report. It only clears `area:*` and
`needs-info`; `duplicate` and `security` stay for a maintainer to remove.

The workflow YAML is maintainer-owned because agents cannot edit
`.github/workflows/*`, so activation requires a maintainer to add
`agent-triage.yml`. The helper, prompt, and tests land first, and `run --issue N`
also works from a manual dispatch or local checkout. A minimal wiring uses the
same `MODEL_SELECTOR` and `OPENCODE_API_KEY` as the other agents, checks out
with `persist-credentials: false`, and grants only the intake writes:

```yaml
name: agent-triage
on:
  issues:
    types: [opened, edited]
  workflow_dispatch:
    inputs:
      issue:
        description: Issue number
        required: true
        type: string
permissions:
  # contents: write is required by the refs/agent-locks/issue-N
  # compare-and-swap around the triage status gate.
  contents: write
  issues: write
concurrency:
  group: agent-triage-${{ github.event.issue.number || inputs.issue }}
  cancel-in-progress: false
jobs:
  triage:
    runs-on: ubuntu-latest
    env:
      GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
      OPENCODE_API_KEY: ${{ secrets.OPENCODE_API_KEY }}
      MODEL_SELECTOR: ${{ vars.OPENCODE_MODEL_SELECTOR }}
      TRIAGE_LOOKUP_SEVERITY: '1'
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          ref: ${{ github.event.repository.default_branch }}
          persist-credentials: false
      # Install the pinned OpenCode CLI the same way agent-todo does.
      - name: Setup OpenCode CLI
        run: |
          if [ -z "${MODEL_SELECTOR:-}" ]; then
            echo "::error::OPENCODE_MODEL_SELECTOR repository variable is unset"
            exit 1
          fi
          npm install --global @opencode/cli@2.4.2
          opencode --version
      - run: scripts/agent/triage.sh run --issue "${{ github.event.issue.number || inputs.issue }}"
```

Create the `OPENCODE_MODEL_SELECTOR` repository variable before enabling the
workflow, as the other agent workflows require; the Setup OpenCode CLI step
fails fast when it is unset. Set it to a model under the `opencode-go` provider,
such as `opencode-go/deepseek-v4.1-flash`; the embedded configs keep the
`opencode-go` provider block and use the variable only for the `model` field.
Triage and the repro gate use the built-in `Backlog` and `Todo` issue statuses;
no custom status option is required. A failed status update stops the triage
run before it posts the comment, so the issue never shows a checklist that was
not applied.

Run the helper directly while tuning a decision:

```bash
scripts/agent/triage.sh analyze --issue 79 --title '[Feature]: Auto-triage' \
  --body-file /tmp/issue-79.md --labels enhancement
scripts/agent/triage.sh duplicates --issue 79 --title 'Auto-triage' \
  --body-file /tmp/issue-79.md --candidates /tmp/search.json
scripts/agent/triage.sh prompt --issue 79 --title 'Auto-triage' \
  --body-file /tmp/issue-79.md --candidates /tmp/search.json
scripts/agent/triage.sh publish --issue 79 --title 'Auto-triage' \
  --body-file /tmp/issue-79.md --dry-run
scripts/agent/triage.sh run --issue 79 --skip-agent
```

What the helper does:

- **Template and kind.** It reads the bug and feature issue-form headings. A
  report that skips required fields gets a checklist comment and the
  `needs-info` label. A `[Bug]` title with a feature-request body (or the
  reverse) is reported as a template mismatch instead of being forced into the
  wrong template.
- **Area and priority.** It maps the issue's `Area` field when present, then
  falls back to whole-token title/body keywords so words such as "digit" and
  "register" do not select `area:git`. The label is one of `area:tabs`,
  `area:git`, `area:llm`, `area:clipboard`, `area:shell`, `area:build`, or
  `area:other`. Priority is a suggestion (`P0`-`P3`); the helper does not
  create a priority label.
- **Duplicates.** It calls `gh search issues` for the title, then compares
  title and body tokens with a conservative Dice score. There is no embedding
  service in the trusted runner, so token similarity is the documented
  assumption. The default threshold is `TRIAGE_DUPLICATE_THRESHOLD=0.55`; a
  duplicate is only reported when the title also overlaps strongly. The
  comment says `Duplicate of #N`, the `duplicate` label is applied, and nothing
  is closed.
- **RUSTSEC.** It extracts `RUSTSEC-YYYY-NNNN`, crate, affected version, and
  patched version, emits a `cargo update -p <crate> --precise <version>` hint,
  and looks up the GHSA CVSS/severity when `TRIAGE_LOOKUP_SEVERITY=1`. If the
  lookup is unavailable the severity is reported as unknown and triage
  continues. The `security` label is applied automatically. An issue that
  already carries the `security` label, such as the scheduled audit workflow's
  `Dependency audit failed` report, is treated as a security report even when
  the body has no RUSTSEC id; it gets `P0`, an unknown severity, and no
  crate/fix hint until someone adds the advisory details.
- **Status gate.** When `needs_info` is true, triage applies the `needs-info`
  label and moves the issue to the built-in `Backlog` status, but never to
  `Todo`. `run` claims the same `refs/agent-locks/issue-N` compare-and-swap ref
  as `agent-todo` before it fetches the issue, runs duplicate search, or invokes
  the agent, and holds it through the label writes, status read/PATCH, and
  comment. A later concurrent `issues.opened` claim loses the ref. If
  `agent-todo` already holds the lock, triage leaves the status unchanged and
  lets the lock holder finish; the maintainer-owned `agent-todo` poll still
  needs a `needs-info` label filter before the gate is fully race-free.
  `agent-todo` only polls issues whose status is `Todo`, so missing reproduction
  steps or success criteria block the transition until a maintainer moves the
  issue to `Todo`. When an edit fills the fields, triage replaces the stale
  `needs-info` label but leaves the status for a maintainer to advance;
  `agent-repro` polls only `Todo` and does not run on `issues.edited`. This is
  why the unprefixed `needs-info` label is separate from the repro-owned
  `agent:needs-info` label.
- **Metrics.** Each run appends triage latency, candidate count, and the
  selected duplicate score to `$GITHUB_STEP_SUMMARY`. Duplicate precision is
  advisory until a maintainer confirms the `duplicate` label; the summary never
  claims an unconfirmed precision.

Every write is delegated to the trusted helper with `issues: write`; the agent
itself gets read-only permissions with env-file reads denied, all glob and grep
access denied, and no shell, edit, network, or subagent access. Agent notes are
redacted with the repro credential patterns before publication. A failed label
add or removal stops before the status update and comment, so the issue is not
left with a comment that describes labels it does not have.
`scripts/agent/tests/triage.sh` covers classification, duplicates, RUSTSEC,
whole-token area matching, redaction, the agent invocation, the lock gate, the
dry-run gate, and the no-close/no-Todo invariant.

## Todo retry policy

`agent-todo` makes at most `MAX_TODO_ATTEMPTS` attempts per failed issue
(default 3). The counter is the number of comments by the marker authors
(`github-actions[bot]` by default, override with `TODO_MARKER_AUTHOR`) carrying
the exact marker `<!-- agent-todo-failed -->` on its own line, so no new storage
is needed and the count survives across workflow runs. `TODO_MARKER_AUTHOR`
accepts a comma-separated list; include every identity that posts the marker
(for example `github-actions[bot],my-agent-bot`) or failures posted by the
omitted identity are not counted. Do not match the
`OpenCode Go agent failed` prefix alone: the legacy publish message
`OpenCode Go agent failed to publish` must not consume the budget, and an
untrusted commenter must not be able to post the marker and force an early
"stuck" result.

`scripts/agent/todo-retry.sh` implements the policy:

```bash
scripts/agent/todo-retry.sh count --issue 65
scripts/agent/todo-retry.sh fail --issue 65 --reason "validation failed"
```

Below the cap it applies `agent:failed`, records the attempt, releases the
lock, comments with the reason, returns the issue to `Todo`, and asks for an
immediate `workflow_dispatch` retry. At the cap it applies `agent:stuck`,
restores `agent:repro-confirmed` for `bug` issues, records `stuck`, posts
`OpenCode Go agent needs-human: <reason>`, sets the status to `stuck` (create
that status option before enabling the helper; do not silently fall back to
`In progress`), and does not dispatch. The counter is a hard stop, not a loop.

Below the cap, if the `bug` repro labels cannot be read or
`agent:repro-confirmed` cannot be restored after `labels.sh` replaces the
`agent:*` labels, the helper leaves the issue `In progress`, does not queue a
retry or dispatch, and exits nonzero. Fix the label API access and retry the
issue manually; do not return an unlabelled bug to `Todo`, because the poll
filter will never claim it. If the failure comment itself cannot be recorded,
the helper parks the issue as `agent:stuck`/`stuck` instead: without the
marker line the attempt consumes no budget, so it must not be retried.

The helper ships in this repository, but it has no effect until a maintainer
applies the following workflow changes. Until then the resolve job's
`fail_issue` still returns the issue to `Todo` unconditionally, so keep the PR
body at `Refs #112` (not `Fixes #112`) and do not close issue #112 on the
strength of this PR alone. The workflow YAML is maintainer-owned because agents
cannot edit `.github/workflows/*`. Merge the helper to `main` before wiring it,
because `agent-todo` restores `scripts/agent/` from the pre-agent base SHA.

Replace the body of the resolve job's `fail_issue`:

```yaml
fail_issue() {
  local issue="$1"
  local reason="$2"
  echo "::error::Issue #$issue: $reason"
  scripts/agent/todo-retry.sh fail --issue "$issue" --reason "$reason"
  exit 1
}
```

Also route the resolve job's no-changes branch (the `git diff --cached --quiet`
case that currently comments, sets status `Todo`, and removes labels) through
the helper directly with a reason such as `produced no changes`, then
`continue` so one no-changes issue does not abort the rest of the resolve
queue. Append `|| true` to the helper call, like the publish path: `fail`
exits 1 on the parked, status, and repro-failure paths, and the resolve step
runs under `set -e`. Do not route it through `fail_issue`: that helper ends
with `exit 1`, which would abort the queue. Otherwise a non-bug issue that
repeatedly yields no changes bypasses the counter and requeues forever.

Also route the publish job's `fail_issue`, which returns the issue to `Todo`
after a push failure, through the same helper. Keep `FAILED=1` so the rest of
the publish queue still runs. The helper adds the standard marker, so publish
failures consume the same budget and cannot loop forever:

```yaml
fail_issue() {
  local issue="$1"
  local reason="$2"
  echo "::error::Issue #$issue: $reason"
  scripts/agent/todo-retry.sh fail --issue "$issue" --reason "publish failed: $reason" || true
  FAILED=1
}
```

Leave the publish job's `fail_publish` unchanged: it keeps the issue
`In progress` for manual review instead of returning it to `Todo`. If the
publish job uses `AGENT_PAT`, include that account in the comma-separated
`TODO_MARKER_AUTHOR` list (for example `github-actions[bot],my-agent-bot`) so
the shared budget counts both comment identities. Ensure that PAT has Actions
write; the job's `actions: write` permission only covers `GITHUB_TOKEN`, so
`gh workflow run` from the publish helper still needs the PAT scope (or that
call must dispatch with `GITHUB_TOKEN`).

Add `actions: write` to the resolve job permissions (and to the publish job if
its `fail_issue` is wired) to make the immediate dispatch work. Without it,
`gh workflow run` returns a permission error; the helper logs a warning and
leaves the issue in `Todo`, so the existing 15-minute schedule remains the
fallback (subject to the dropped slots in #103). No new secret is required: the
dispatch uses the job's existing `GH_TOKEN`.

Give the model run its own 45-minute cap so a hung agent still leaves time for
this bookkeeping inside the 60-minute job. Wrap the existing `opencode`
invocation; do not add an early `fail_issue` on the timeout path:

```yaml
OPENCODE_RC=0
timeout --kill-after=60 2700 env -u GH_TOKEN opencode --standalone run \
  ... || OPENCODE_RC=$?
```

`fail_issue` executes `scripts/agent/` helpers, so it must only run after the
existing trusted-helper restore (`git checkout "$BASE_SHA" --
scripts/agent/ ...`) and token handling. Classify the timeout codes inside
the existing post-restore block, after the tokens are re-exported:

```yaml
if [ "$OPENCODE_RC" -ne 0 ]; then
  export GH_TOKEN="$GH_TOKEN_SAVED" OPENCODE_API_KEY="$OPENCODE_API_KEY_SAVED"
  if [ "$OPENCODE_RC" -eq 124 ] || [ "$OPENCODE_RC" -eq 137 ]; then
    fail_issue "$ISSUE_NUMBER" "opencode timed out after 45m"
  else
    fail_issue "$ISSUE_NUMBER" "opencode run failed"
  fi
fi
```

Calling `fail_issue` before the restore would execute agent-modified helper
code with `GH_TOKEN` in the environment.

The helper also appends `#N: attempt N/3 - retry queued`,
`#N: attempt N/3 - retry blocked, manual repair needed`,
`#N: attempt N/3 - needs human`, or
`#N: attempt N/3 - comment failed, parked for human` to
`$GITHUB_STEP_SUMMARY` for each failure.
Deterministic guard failures (`validation failed`, protected paths,
credential-like strings) follow the same path and stop after the cap instead of
retrying forever.

## Supply chain

The dependency and release policy lives in `deny.toml`, `codeql-config.yml`,
`zizmor.yml`, `typos.toml`, and `.markdownlint-cli2.jsonc`. The full wiring for
the `deny`, `codeql`, `zizmor`, `typos`, and `markdownlint` jobs, SBOM/signature
assets, and patch-only Dependabot auto-merge is in
[docs/SUPPLY-CHAIN.md](SUPPLY-CHAIN.md). The workflow YAML is maintainer-owned
because agents cannot edit `.github/workflows/*`.

Render an audit failure with the RUSTSEC ID, affected crate, CVSS, and fix
command before posting the `security` issue:

```bash
cargo audit --json > audit.json || true
scripts/ci/audit-report.sh render --input audit.json --output audit-report.md
```

Generate and verify release artifacts locally with:

```bash
scripts/release/sbom.sh generate --artifact dist/repterm_<version>_amd64.deb
scripts/release/sign.sh sign --key "$GPG_KEY_ID" --dir dist
scripts/release/sign.sh verify dist/*.asc
```

Keep the signing key in `RELEASE_GPG_PRIVATE_KEY`/`RELEASE_GPG_KEY_ID` secrets,
with any passphrase in `RELEASE_GPG_PASSPHRASE`, and import it only inside the
signing step. Never place a private key in a helper, argument, or log.

## Security fixes

`scripts/agent/secfix.sh` turns a RUSTSEC advisory into a tested Cargo.lock
change or a `needs-human` migration plan. It is the helper behind #82; the
workflow YAML is maintainer-owned because agents cannot edit
`.github/workflows/*`. The helper and its tests land first, so keep #82 open
until the workflow below is active. The `audit` workflow remains the source of
the advisory list; this helper only fixes one advisory at a time.

```bash
# Prepare a safe update and write the PR/comment body plus a status file.
scripts/agent/secfix.sh prepare --issue 48 --crate demo \
  --advisory RUSTSEC-YYYY-NNNN \
  --output /tmp/secfix-report.md --status-file /tmp/secfix-status.env

# An audit issue must carry the RUSTSEC id and a `| Package | Version |` row.
# Otherwise pass --crate/--advisory explicitly.
scripts/agent/secfix.sh prepare --issue 48 --output /tmp/secfix-report.md

# Publish the prepared change, or comment the plan when no safe update exists.
scripts/agent/secfix.sh publish --report /tmp/secfix-report.md \
  --issue 48 --dry-run

# One-shot workflow entry point: prepare, then publish.
scripts/agent/secfix.sh run --issue 48 --crate demo \
  --advisory RUSTSEC-YYYY-NNNN --dry-run

# After a later audit is clean, close the RUSTSEC issue from the audit workflow.
scripts/agent/secfix.sh close-fixed --issue 48 \
  --advisory RUSTSEC-2026-0370 --audit-log audit.log --audit-rc 0 \
  --repo arepresas/repterm
```

`prepare` runs `cargo update -p <crate>`, captures `cargo audit` before and
after, and runs `cargo fmt --all -- --check`,
`cargo clippy --all-targets -- -D warnings`, `cargo test`, and `cargo build`.
Every one of these runs with `GH_TOKEN`, `GITHUB_TOKEN`,
`AGENT_PAT`, and `OPENCODE_API_KEY` unset, so dependency build scripts cannot
read a token from the environment. Run `prepare` in its own job with no write
token; the build scripts still share the checkout with the helper, so the
publish job must use a fresh checkout and run no untrusted code. The report
contains the before/after audit logs, the gate table, the `Cargo.lock` diff,
`cargo tree -i <crate>` reverse dependencies, and a SHA-256 snapshot of the
lock taken immediately after `cargo update`. If a gate rewrites the lock, the
snapshot no longer matches and the result is `Status: failed`; `publish`
refuses any lock whose hash differs from the report. When `--crate` or
`--advisory` is omitted, `prepare` reads the issue title/body and the
audit-style `| Package | ... |` row; the issue title
`RUSTSEC-...: <crate> is unmaintained` is the fallback. If the body has
multiple advisory rows, the row that names the selected advisory wins; an
ambiguous issue requires `--crate`. The automatic path is not active yet: `.github/workflows/audit.yml` is
unchanged by this PR and still opens a generic `Dependency audit failed`
issue with no RUSTSEC id or package/version row, so scheduled and
`workflow_run` triggers cannot resolve a crate unaided. Update that workflow
to emit both fields (and to call `close-fixed` with the audit exit status),
or pass `--crate` and `--advisory` explicitly on a manual run, which works
today. Keep #82 open until that maintainer wiring lands. The only allowed change is `Cargo.lock`;
`.github/`, `.env*`, `scripts/agent/`, `scripts/perf/`, `scripts/repro/`,
`AGENTS.md`, `commitlint.config.js`, source files, and credential-like strings
fail closed.
A failed gate or guardrail writes `Status: failed`, lists the offending path
or lock change in the report, and exits 1 so the caller opens a draft PR and
applies `agent:failed` to both the issue and the PR.

A patch or minor update that clears the target advisory, passes the local
gates, and has no audit tool error is published. `cargo audit` can still
fail for unrelated advisories in an `ok` report; only the target advisory
gates the `Fixes #N` ref with a PR title such as
`fix(deps): bump zvariant past RUSTSEC-2026-0370`. A major version transition,
an update that leaves the advisory in the audit, or an unmaintained crate with
no patched release produces `Status: needs-human`: the report explains the
reverse dependency path and migration options, the PR is draft, and the
`needs-human` label is applied. The helper does not rewrite source code or
remove an advisory from `.cargo/audit.toml`; a human owns that migration.
Because `cargo audit` suppresses IDs listed in `.cargo/audit.toml`, an advisory
that is still ignored is always `needs-human` and never counts as fixed.
`Fixes #N` is emitted only when the advisory was reported by the before-audit,
is absent from the after-audit, and is not listed in `.cargo/audit.toml`.
Otherwise the report uses `Refs #N`.

`publish` never commits or pushes anything except `Cargo.lock`, verifies the
lock against the report hash, and disables commit/push hooks (`--no-verify`).
A ready or `needs-human` branch that contains any other tracked or untracked
path is refused. A `failed` branch commits only `Cargo.lock` and keeps the gate
evidence in the report, so the draft PR still exists. When
there is no lock change to publish, it posts the plan as an issue comment
instead of creating an empty PR. The `needs-human` and `agent:failed` labels
are applied to the issue as well as the PR, so the next scheduled run skips a
`needs-human` or `agent:failed` issue. A successful rerun clears both labels
from the issue so the resolver can pick it up again. `close-fixed` only closes
the issue when its `--audit-rc` is zero, the advisory string is absent, and
`.cargo/audit.toml` no longer
ignores it; a failed audit, a still-reported advisory, or a still-ignored
advisory keeps the issue open. An empty audit log is accepted only when
`--audit-rc` is zero, because a clean audit may write its summary to stderr
(`cargo audit >audit.log 2>&1` still captures both).

The `audit` workflow opens/updates the security issue. Add a step to the audit
workflow that captures the `cargo audit` exit status and runs `close-fixed` for
each open RUSTSEC issue, passing that status as `--audit-rc`. Do not close from
a PR comment alone: the audit log is the evidence. The helper needs
`contents: write`, `pull-requests: write`, and `issues: write`; pass `AGENT_PAT`
only to the publish/close steps so downstream CI runs. A minimal maintainer
wiring is:

```yaml
name: agent-secfix
on:
  schedule:
    - cron: '0 7 * * 1'
  workflow_dispatch:
    inputs:
      crate:
        description: Cargo package name
        required: true
        type: string
      advisory:
        description: RUSTSEC id
        required: true
        type: string
      issue:
        description: Issue number
        required: true
        type: string
  workflow_run:
    workflows: [audit]
    types: [completed]

permissions: {}

concurrency:
  group: agent-secfix
  cancel-in-progress: false

jobs:
  prepare:
    if: >-
      github.event_name != 'workflow_run' ||
      github.event.workflow_run.conclusion != 'cancelled'
    runs-on: ubuntu-latest
    timeout-minutes: 60
    permissions:
      contents: read
      issues: read
      actions: read
    outputs:
      crate: ${{ steps.meta.outputs.crate }}
      advisory: ${{ steps.meta.outputs.advisory }}
      issue: ${{ steps.meta.outputs.issue }}
      credential_failed: ${{ steps.status.outputs.CREDENTIAL_FAILED }}
    env:
      CRATE: ${{ inputs.crate }}
      ADVISORY: ${{ inputs.advisory }}
      ISSUE: ${{ inputs.issue }}
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          persist-credentials: false
      - uses: dtolnay/rust-toolchain@39008827e6b4319a349e9a42dfc90579dd25f1ca # stable
        with:
          toolchain: 1.99.1
      # A schedule or workflow_run has no dispatch inputs. Resolve the oldest
      # open RUSTSEC issue with a read-only token. This job has no write token;
      # the cargo gates also unset this value for their child processes.
      - name: Resolve advisory
        if: github.event_name != 'workflow_dispatch'
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          set -euo pipefail
          issue_json="$(gh issue list --repo "$GITHUB_REPOSITORY" --state open \
            --label security --json number,title,body,labels --jq '
              map(select((((.title // "") + " " + (.body // ""))
                | test("RUSTSEC-[0-9]{4}-[0-9]{4}"))))
              | map(select(([.labels[]?.name] | index("needs-human") == null)
                and ([.labels[]?.name] | index("agent:failed") == null)))
              | sort_by(.number) | first // empty')"
          if [ -z "$issue_json" ]; then
            echo "No open RUSTSEC issue to fix."
            exit 0
          fi
          issue="$(jq -r '.number' <<<"$issue_json")"
          advisory="$(jq -r '.title + "\n" + (.body // "")' <<<"$issue_json" \
            | grep -oE 'RUSTSEC-[0-9]{4}-[0-9]{4}' | head -n1 || true)"
          crate="$(jq -r '.body // ""' <<<"$issue_json" | awk -F'|' -v adv="$advisory" '
            /^\|/ {
              n = $2
              v = $3
              gsub(/^[ \t]+|[ \t]+$/, "", n)
              gsub(/^[ \t]+|[ \t]+$/, "", v)
              if (n ~ /^[A-Za-z0-9][A-Za-z0-9._-]*$/ && v ~ /^[0-9]/) {
                rows++
                if (index($0, adv) > 0) matched = n
                else if (first == "") first = n
              }
            }
            END {
              if (matched != "") print matched
              else if (rows == 1) print first
              else if (rows > 1) print "__AMBIGUOUS__"
            }')"
          if [ "$crate" = "__AMBIGUOUS__" ]; then
            echo "Issue #${issue} has multiple advisory rows; pass --crate." >&2
            exit 1
          fi
          if [ -z "$crate" ]; then
            crate="$(jq -r '.title' <<<"$issue_json" \
              | sed -nE 's/^RUSTSEC-[0-9]{4}-[0-9]{4}: ([A-Za-z0-9._-]+) is unmaintained.*/\1/p' \
              | head -n1)"
          fi
          if [ -z "$advisory" ] || [ -z "$crate" ]; then
            echo "Could not parse the advisory issue." >&2
            exit 1
          fi
          {
            echo "CRATE=$crate"
            echo "ADVISORY=$advisory"
            echo "ISSUE=$issue"
          } >>"$GITHUB_ENV"
      # Capture the trusted identities before any cargo build script runs. A
      # compromised dependency can append to $GITHUB_ENV, so the publish job
      # must not read crate/advisory/issue back after the gates.
      - name: Export metadata
        id: meta
        if: env.CRATE != ''
        run: |
          {
            echo "crate=${CRATE}"
            echo "advisory=${ADVISORY}"
            echo "issue=${ISSUE}"
          } >>"$GITHUB_OUTPUT"
      - name: Prepare branch
        if: env.CRATE != ''
        run: git checkout -B "agent/secfix-${CRATE}" origin/main
      - run: cargo install cargo-audit --locked
        if: env.CRATE != ''
      - name: Prepare
        if: env.CRATE != ''
        # A failed gate still needs the draft PR and its evidence.
        continue-on-error: true
        run: |
          scripts/agent/secfix.sh prepare --crate "$CRATE" --advisory "$ADVISORY" \
            --issue "$ISSUE" \
            --output "$RUNNER_TEMP/secfix/secfix-report.md" \
            --status-file "$RUNNER_TEMP/secfix/secfix-status.env"
      # The status file carries CREDENTIAL_FAILED=1 when prepare restored
      # the base lock after a credential-like diff. Skip both uploads then:
      # the restored lock and redacted report are safe, but there is nothing
      # to publish and no evidence worth keeping as an artifact.
      - name: Read prepare status
        id: status
        if: env.CRATE != ''
        continue-on-error: true
        run: |
          if [ -f "$RUNNER_TEMP/secfix/secfix-status.env" ]; then
            grep -E '^CREDENTIAL_FAILED=' \
              "$RUNNER_TEMP/secfix/secfix-status.env" >>"$GITHUB_OUTPUT" || true
          fi
      - name: Upload prepared lock
        if: env.CRATE != '' && steps.status.outputs.CREDENTIAL_FAILED != '1'
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7
        with:
          name: secfix-lock
          path: Cargo.lock
          if-no-files-found: error
      - name: Upload report and status
        if: env.CRATE != '' && steps.status.outputs.CREDENTIAL_FAILED != '1'
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7
        with:
          name: secfix-evidence
          path: ${{ runner.temp }}/secfix
          if-no-files-found: error

  publish:
    needs: prepare
    # No artifact was uploaded when prepare hit the credential guardrail
    # (CREDENTIAL_FAILED=1) or found nothing to fix; skip instead of failing
    # on a missing download.
    if: >-
      needs.prepare.outputs.crate != '' &&
      needs.prepare.outputs.credential_failed != '1'
    runs-on: ubuntu-latest
    timeout-minutes: 30
    permissions:
      contents: write
      pull-requests: write
      issues: write
      actions: read
    env:
      CRATE: ${{ needs.prepare.outputs.crate }}
      ADVISORY: ${{ needs.prepare.outputs.advisory }}
      ISSUE: ${{ needs.prepare.outputs.issue }}
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          ref: main
          fetch-depth: 0
          persist-credentials: false
      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8
        with:
          name: secfix-lock
          path: ${{ runner.temp }}/secfix-lock
      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8
        with:
          name: secfix-evidence
          path: ${{ runner.temp }}/secfix
      # This job never ran the untrusted build scripts. The helper is a fresh
      # checkout and only the prepared lock and report cross the job boundary.
      - name: Apply prepared lock
        run: |
          set -euo pipefail
          git checkout -B "agent/secfix-${CRATE}" origin/main
          cp -- "$RUNNER_TEMP/secfix-lock/Cargo.lock" Cargo.lock
      - name: Publish
        env:
          GH_TOKEN: ${{ secrets.AGENT_PAT || secrets.GITHUB_TOKEN }}
        run: |
          set -euo pipefail
          export PATH="/usr/local/bin:/usr/bin:/bin"
          export GIT_CONFIG_GLOBAL="$RUNNER_TEMP/gitconfig"
          : >"$GIT_CONFIG_GLOBAL"
          git config --local user.name "github-actions[bot]"
          git config --local user.email "41898282+github-actions[bot]@users.noreply.github.com"
          git config --local core.hooksPath /dev/null
          gh auth setup-git
          scripts/agent/secfix.sh publish \
            --report "$RUNNER_TEMP/secfix/secfix-report.md" \
            --issue "$ISSUE"
```

The prepare job has no write token: the only secret it can reach is the
read-only `GITHUB_TOKEN`, and the helper unsets it for the cargo gates. The
publish job is a fresh checkout that downloads only `Cargo.lock`, the report,
and the status file, so a dependency build script cannot rewrite the helper,
`$GITHUB_PATH`, `$GITHUB_ENV`, or `.git` in the token-bearing job. The report
hash binds the prepared lock to the publish step. `run` remains the same
prepare/publish pair for a single local job; it is convenient for inspection
but is not the trusted isolation boundary. If you use `run` in one job, keep
the publish step in a separate job or sandbox after the gates.

## Metrics

Record one entry per issue run after validation:

```bash
scripts/agent/metrics.sh record \
  --file agent-metrics.json \
  --issue 65 \
  --attempt 1 \
  --duration 420 \
  --fmt 12 --clippy 25 --test 90 --build 40
```

`agent-metrics.json` is a JSON array. Each entry contains the issue, model,
attempt, status, total duration, per-gate timings (`fmt`, `clippy`, `test`,
`build`), repository, workflow, run id, and run URL. Timestamps can be supplied
with `--started-at` and `--finished-at`; the total is derived when
`--duration` is omitted. The file is git-ignored so it is never committed with
agent changes.

Render the table into the job summary and keep the JSON as an artifact:

```bash
scripts/agent/metrics.sh summary --file agent-metrics.json >> "$GITHUB_STEP_SUMMARY"
```

```yaml
- uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7
  if: always()
  with:
    name: agent-metrics
    path: agent-metrics.json
    if-no-files-found: ignore
```

For a historical graph, feed the same JSON to `github-action-benchmark` or
publish a small `gh-pages` badge. Keep the artifact as the source of truth;
the graph is optional.

Recommended fields for triage are already in the summary: issue, model,
attempt, status, and the four gate timings. A long `test` time with a short
`build` usually means the agent is blocked in the Rust test suite; a long total
with empty gate timings usually means the model run itself is slow.

## PR check runs

`agent-review` and `agent-fix-review` run from the default branch on a
`workflow_run`, so GitHub attaches their jobs to `main`, not the pull request.
[`scripts/ci/check-run.sh`](../scripts/ci/check-run.sh) publishes a Check Run on
the PR head SHA so the PR shows live review/fix progress and links back to the
trusted run. The helper reads only trusted metadata: pass the head SHA resolved
by the workflow, or a PR number for `issue_comment` and `workflow_dispatch`.

> **Activation:** this helper is inert until the protected workflow YAML is
> updated. Keep #111 open until a maintainer wires the two jobs and adds
> `scripts/ci/` to the protected and restore/clean lists.

The workflow YAML is maintainer-owned (see the scope note above), so wire the
helper into the privileged `agent-review` job and the `agent-fix-review` `fix`
job. Both jobs need `checks: write`. The check-run steps only touch trusted
metadata; start the check after the PR resolves, then complete it from an
`if: always()` step so failures and cancellations never leave an in-progress
check behind.

Add `checks: write` to the job permissions:

```yaml
permissions:
  contents: read
  pull-requests: write
  issues: write
  checks: write
```

Start the review check after the existing `Resolve PR number` step. Copy the
helper to `$RUNNER_TEMP` while the checkout is still trusted, then use that copy
for the completion step too:

```yaml
      - name: Stage check-run helper
        run: cp scripts/ci/check-run.sh "$RUNNER_TEMP/check-run.sh"

      - name: Start review check
        id: check
        if: steps.pr.outputs.resolved == 'true'
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          "$RUNNER_TEMP/check-run.sh" start \
            --name agent-review \
            --head-sha "${{ steps.pr.outputs.head_sha }}" \
            --pr "${{ steps.pr.outputs.pr_number }}" \
            --title "Review running" \
            --summary "Trusted review for PR #${{ steps.pr.outputs.pr_number }} is running."
```

Complete it after the comment step. Add `id: comment` to the comment step and
write its URL to `$GITHUB_OUTPUT` as `url`; an empty URL is fine when the run
skips the comment.

```yaml
      - name: Complete review check
        if: always()
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          CHECK_RUN_ID: ${{ steps.check.outputs.check_run_id }}
          JOB_STATUS: ${{ job.status }}
          REVIEWED: ${{ steps.review.outputs.reviewed }}
          REVIEW_COMMENT_URL: ${{ steps.comment.outputs.url }}
          REVIEW_FILE: /tmp/review-cut.md
        run: |
          case "$JOB_STATUS" in
            success) conclusion=success ;;
            cancelled) conclusion=cancelled ;;
            *) conclusion=failure ;;
          esac
          if [ "$conclusion" = "success" ] && [ "$REVIEWED" != "true" ]; then
            conclusion=neutral
          fi
          verdict=""
          if [ "$JOB_STATUS" = "success" ] && [ "$REVIEWED" = "true" ]; then
            verdict="$(awk '/^## Verdict$/{getline; getline; print; exit}' "${REVIEW_FILE:-/tmp/review-cut.md}" 2>/dev/null | tr -d '\r' || true)"
          fi
          [ -n "$verdict" ] || verdict="$conclusion"
          "$RUNNER_TEMP/check-run.sh" finish \
            --name agent-review \
            --check-run-id "$CHECK_RUN_ID" \
            --conclusion "$conclusion" \
            --title "Verdict: $verdict" \
            --summary "Review finished for PR #${{ steps.pr.outputs.pr_number }}." \
            --review-comment-url "$REVIEW_COMMENT_URL"
```

The fix job checks out the PR head inside its long step, so copy the helper to
`$RUNNER_TEMP` in the start step (before that checkout) and invoke the copy from
the `if: always()` step. Never execute a helper from a PR checkout while
`checks: write` is available.

`finish` exits 0 with a warning when `start` was skipped, so an unresolved or
moved PR does not fail the job. Pass `--require-check` when the workflow should
treat a missing check run as an error instead.

For `agent-fix-review`, add `checks: write` to the `fix` job and use the same
two steps with `--name agent-fix-review` and `--head-sha "$REVIEWED_SHA"` (or
`--pr "$PR_NUMBER"`). Set `REVIEW_FILE: /tmp/review.md` in its completion step
because `agent-fix-review` writes its review there. The attempt counter is a
local of the long fix step, so expose `next_attempt` and `max_attempts` as step
outputs before calling `start`, then pass `--attempt "$NEXT_ATTEMPT"
--max-attempts "$MAX_ATTEMPTS"` to include `(attempt N/M)` in the title. The
helper only writes the base repository check run; fork PRs never run auto-fix,
and the review check still appears on the base repo.

Run the helper directly while tuning a workflow:

```bash
scripts/ci/check-run.sh start --name agent-review --pr 111 --title "Review running"
scripts/ci/check-run.sh finish --name agent-review --check-run-id 12345 \
  --conclusion success --title "Verdict: Approve"
```

## Docs sync

`scripts/check-docs.sh` is the landed local part of #81 (refs only).
`cargo test` runs it through `tests/docs_scripts.rs`, so drift fails the
existing `ci / test` job without editing a workflow. Issue #81 stays open until
the maintainer-owned `agent-docsync` workflow and the capped docs-only autofix
land. Run the check directly before opening a PR:

```bash
scripts/check-docs.sh
```

The check compares code with docs in both directions:

- every `Settings` field must have a `Settings::default` entry, a
  `settings.example.json` key, and a README `## Settings file` row, and every
  README default must match `settings.example.json`;
- every `Ctrl` shortcut handled by `consume_key` or an explicitly listed manual
  binding must have a README Controls row, and every Controls row must still
  match a shortcut in the code; a new raw `key_pressed` or `egui_term::Binding`
  shortcut fails the check until it is added to the manual list;
- every `PermissionDecision` variant and `ExecRisk` level must appear in
  `docs/SECURITY-AGENT.md`;
- the README footer width must match `FOOTER_MIN_WIDTH`.

`CHANGELOG.md` is intentionally not checked: release-please owns it and rewrites
it from Conventional Commits.

`agent-docsync` is the remaining #81 automation for PR comments, labels, and
docs-only fixes; it is not yet landed in `.github/workflows/`, so #81 stays open
until it does. The remaining work includes a `Docs drift` comment with a
suggested docs patch and the capped docs-only autofix. When a maintainer wires
it, the workflow must run the read-only check first, then post or update the
comment and apply `docs:drift` (created once by a maintainer). Keep
PR-controlled code away from write tokens: the check job has
`contents: read` and persists no credentials, and a separate job downloads the
log and performs the comment and label writes. The capped `fix(docs)` push
uses the same `AGENT_PAT` flow as `agent-fix-review`, touches docs only, and is
capped at one commit per PR; a human still merges. The workflow YAML is
maintainer-owned because agents cannot edit `.github/workflows/*`. A minimal
same-repo wiring is:

```yaml
name: agent-docsync
on:
  pull_request:
permissions:
  contents: read
jobs:
  check:
    runs-on: ubuntu-latest
    outputs:
      failed: ${{ steps.docs.outputs.failed }}
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          persist-credentials: false
      - name: Check docs
        id: docs
        run: |
          set +e
          scripts/check-docs.sh > docs-drift.log 2>&1
          echo "failed=$?" >> "$GITHUB_OUTPUT"
      - name: Keep the drift log
        if: steps.docs.outputs.failed != '0'
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7
        with:
          name: docs-drift
          path: docs-drift.log
  comment:
    needs: check
    if: needs.check.outputs.failed != '0'
    runs-on: ubuntu-latest
    permissions:
      actions: read
      contents: read
      pull-requests: write
      issues: write
    steps:
      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8
        with:
          name: docs-drift
      - name: Comment drift
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          GH_REPO: ${{ github.repository }}
        run: |
          body="$(printf '## Docs drift\n\n```text\n%s\n```\n' \
            "$(cat docs-drift.log)")"
          gh pr comment "${{ github.event.pull_request.number }}" --body "$body"
          gh pr edit "${{ github.event.pull_request.number }}" --add-label docs:drift
```

Fork PRs get a read-only `GITHUB_TOKEN` under `pull_request`, so the comment
job cannot write there. Add a `workflow_run` companion like `agent-review` that
runs with `pull-requests: write`, downloads the artifact, and never checks out
or executes PR code.

Put any docs-only autofix in a separate job that checks out the PR with
`persist-credentials: false` and receives `AGENT_PAT` only in the publish step.
Re-run the checker after the fix; do not push when another non-doc path changed
or when the PR already has a `fix(docs)` commit.

## Flaky-test hunter

`cargo test` flakes from PTY timing, headless `egui`, and git races turn CI red
without a real code change. Do not add a blind retry or a `fix(ci)` loop:
retries hide the flake and make `agent-fix-review` edit code that is not
broken. `scripts/ci/flaky.sh` distinguishes deterministic failures from flakes
and quarantines the flakes behind an issue.

```bash
# Extract failures from the failed cargo test or nextest log.
scripts/ci/flaky.sh failed --log test.log --output failed.txt

# Rerun the failed cases three times; each round keeps JUnit output.
scripts/ci/flaky.sh rerun --failed-tests failed.txt --junit-dir junit \
  --rounds 3 --retries 3 --partition count:1/1 --seed "$GITHUB_RUN_ID"

# deterministic == failed every round; flaky == failed some rounds or failed
# an attempt and passed on retry; a test that passes every rerun with no
# failed attempt is not-reproduced and is never quarantined.
scripts/ci/flaky.sh classify --failed-tests failed.txt --junit-dir junit \
  --output classification.tsv

# On a PR: classification, seed, redacted log slice, RUST_BACKTRACE=1 repro.
scripts/ci/flaky.sh comment --pr 83 --classification classification.tsv \
  --log test.log --seed "$GITHUB_RUN_ID"

# On main: reuse or open `flaky-test: <name>` with the flaky label and prepare a
# quarantine PR that adds #[ignore] + TODO(#N) and applies agent:quarantine.
# Add --apply to make the edit and open the PR for a human to merge.
# Needs GITHUB_REPOSITORY set (export it or pass the repo through the
# environment); without it, pass --issue N to edit the file locally and skip
# the PR.
GITHUB_REPOSITORY=owner/repo \
  scripts/ci/flaky.sh quarantine --test tests::pty_resize --apply

# History artifact, trend, and `flaky: N open` badge for the job summary.
scripts/ci/flaky.sh history summary --file flaky-history.json \
  --summary --open 2
```

`run` chains the pieces for local or single-job use. It exits 1 only when at
least one test is deterministic, so a flaky-only failure can be reported without
triggering `agent-fix-review`. `flaky-history.json` is an artifact (git-ignored
like `agent-metrics.json`); keep it as the source of truth and chart the trend
from it. Target less than 5% flaky classifications.

The workflow YAML is maintainer-owned because agents cannot edit
`.github/workflows/*`. `agent-flaky.yml` should run after a failed `ci` run. It
must check out the code the failed run actually tested (the PR head for a pull
request, the pushed commit for `main`) in a `contents: read` job with
`persist-credentials: false`, download the failed run's log artifact, and rerun
there. A separate trusted job on the default branch consumes the uploaded JUnit,
re-classifies it with the default-branch helper, and uses that result for
comments, history, and quarantine; it never reruns the
default branch for a PR failure. The `ci` test job needs to upload its
`test.log` (or a failed-test list) as an artifact; if it does not, the job
should warn and stop rather than re-run untrusted code. Keep the helper
restore/clean rules from the scope note above. A minimal shape is:

```yaml
name: agent-flaky
on:
  workflow_run:
    workflows: [ci]
    types: [completed]
permissions: {}
jobs:
  triage:
    if: github.event.workflow_run.conclusion == 'failure'
    runs-on: ubuntu-latest
    timeout-minutes: 30
    permissions:
      contents: read
      actions: read
    env:
      GITHUB_REPOSITORY: ${{ github.repository }}
      FLAKY_SEED: ${{ github.event.workflow_run.id }}
    steps:
      # Rerun exactly what the failed run tested: the PR head for a pull
      # request, the pushed commit for main. This job is read-only and never
      # receives AGENT_PAT, so PR code cannot use issues: write. GH_TOKEN is
      # scoped to the download step only; the helper and cargo run without it.
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          repository: ${{ github.event.workflow_run.head_repository.full_name }}
          ref: ${{ github.event.workflow_run.head_sha }}
          persist-credentials: false
          allow-unsafe-pr-checkout: true
      - uses: dtolnay/rust-toolchain@39008827e6b4319a349e9a42dfc90579dd25f1ca # stable
        with:
          toolchain: 1.99.1
      # Match the ci test job so a rerun of scripts/repro tests behaves like the
      # failed run instead of falling back to the unsandboxed path.
      - name: Install bubblewrap
        run: |
          set -euo pipefail
          sudo apt-get update
          sudo apt-get install --yes bubblewrap
          # Ubuntu 24.04 restricts unprivileged user namespaces.
          if sysctl -n kernel.apparmor_restrict_unprivileged_userns >/dev/null 2>&1; then
            sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0
          fi
      - run: env -u GH_TOKEN cargo install cargo-nextest --locked
      - name: Download the failed run log
        id: log
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          set -euo pipefail
          mkdir -p artifacts
          if ! gh run download "${{ github.event.workflow_run.id }}" \
            -n test-log -D artifacts; then
            echo "::warning::ci did not upload a test-log artifact; flaky triage skipped."
            echo "has_log=false" >> "$GITHUB_OUTPUT"
            exit 0
          fi
          echo "has_log=true" >> "$GITHUB_OUTPUT"
      - if: steps.log.outputs.has_log == 'true'
        run: |
          set -euo pipefail
          # The checkout above is PR-controlled code. Restore the helper from
          # the base repository before it runs or classifies anything: origin
          # points at the fork here, so fetch the base explicitly.
          git fetch --depth=1 "https://github.com/${{ github.repository }}.git" \
            "${{ github.event.repository.default_branch }}"
          git checkout FETCH_HEAD -- scripts/ci/
          env -u GH_TOKEN scripts/ci/flaky.sh failed \
            --log artifacts/test.log --output failed.txt
          [ -s failed.txt ] || exit 0
          env -u GH_TOKEN scripts/ci/flaky.sh rerun --failed-tests failed.txt \
            --junit-dir junit --seed "$FLAKY_SEED"
          # Do not classify here: PR test code may rewrite scripts/ci/. The
          # trusted report job re-classifies the downloaded JUnit with the
          # default-branch helper.
      - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7
        if: always()
        with:
          name: flaky-triage
          path: |
            failed.txt
            junit/
            artifacts/test.log
          if-no-files-found: ignore
  report:
    needs: triage
    if: always() && (needs.triage.result == 'success' || needs.triage.result == 'failure')
    runs-on: ubuntu-latest
    permissions:
      contents: write
      actions: read
      issues: write
      pull-requests: write
    env:
      GH_TOKEN: ${{ secrets.AGENT_PAT || secrets.GITHUB_TOKEN }}
      GITHUB_REPOSITORY: ${{ github.repository }}
      FLAKY_SEED: ${{ github.event.workflow_run.id }}
      HEAD_BRANCH: ${{ github.event.workflow_run.head_branch }}
      WORKFLOW_EVENT: ${{ github.event.workflow_run.event }}
      HEAD_SHA: ${{ github.event.workflow_run.head_sha }}
      HEAD_OWNER: ${{ github.event.workflow_run.head_repository.owner.login }}
    steps:
      # Trusted default-branch helper only; never check out PR code here.
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          ref: ${{ github.event.repository.default_branch }}
          persist-credentials: false
      - run: gh auth setup-git
      # workflow_run.pull_requests is empty for fork PRs, so resolve the PR
      # from the run head (same lookup agent-perf-comment.yml uses).
      # `gh pr list --jq` takes only a jq expression, so pipe to jq for --arg.
      # workflow_run.pull_requests is empty for fork PRs, so resolve from the
      # run head SHA (same lookup agent-perf-comment.yml uses).
      - name: Resolve PR
        id: pr
        run: |
          set -euo pipefail
          PR_NUMBER="$(gh pr list --repo "$GITHUB_REPOSITORY" --state open \
            --limit 100 --json number,headRefOid \
            | jq --arg sha "$HEAD_SHA" -r \
              '[.[] | select(.headRefOid == $sha)][0].number // empty')"
          if [ -z "${PR_NUMBER:-}" ] && [ "${HEAD_OWNER:-}" = "${GITHUB_REPOSITORY%%/*}" ]; then
            PR_NUMBER="$(gh pr list --repo "$GITHUB_REPOSITORY" --state open \
              --limit 100 --json number,headRefName \
              | jq --arg branch "$HEAD_BRANCH" -r \
                '[.[] | select(.headRefName == $branch)][0].number // empty')"
          fi
          if [ -n "${PR_NUMBER:-}" ]; then
            resolved="$(gh pr view "$PR_NUMBER" --repo "$GITHUB_REPOSITORY" \
              --json headRefOid --jq .headRefOid)"
            [ "$resolved" = "$HEAD_SHA" ] || PR_NUMBER=""
          fi
          echo "pr_number=${PR_NUMBER:-}" >> "$GITHUB_OUTPUT"
      - run: |
          set -euo pipefail
          mkdir -p triage
          PR_NUMBER="${{ steps.pr.outputs.pr_number }}"
          if ! gh run download "${{ github.run_id }}" -n flaky-triage -D triage; then
            echo "::warning::no flaky-triage artifact; nothing to report."
            exit 0
          fi
          [ -s triage/failed.txt ] || exit 0
          # Re-classify with the trusted default-branch helper: the PR-writable
          # triage job never produces the classification.tsv used below.
          scripts/ci/flaky.sh classify \
            --failed-tests triage/failed.txt \
            --junit-dir triage/junit \
            --output triage/classification.tsv
          [ -s triage/classification.tsv ] || exit 0
          # Restore the previous history artifact so the trend and badge reflect
          # more than this one failed run on an ephemeral runner.
          prev="$(gh run list --workflow=agent-flaky.yml --status success \
            --branch main --limit 1 --json databaseId --jq '.[0].databaseId' 2>/dev/null || true)"
          if [ -n "$prev" ]; then
            gh run download "$prev" -n flaky-history -D history || true
            cp -f history/flaky-history.json flaky-history.json 2>/dev/null || true
          fi
          if [ -n "$PR_NUMBER" ]; then
            scripts/ci/flaky.sh comment --pr "$PR_NUMBER" \
              --classification triage/classification.tsv \
              --junit-dir triage/junit --log triage/artifacts/test.log \
              --seed "$FLAKY_SEED"
          fi
          args=(--file flaky-history.json \
            --classification triage/classification.tsv --seed "$FLAKY_SEED")
          if [ -n "$PR_NUMBER" ]; then
            args+=(--pr "$PR_NUMBER")
          fi
          scripts/ci/flaky.sh history import "${args[@]}"
          scripts/ci/flaky.sh history summary --file flaky-history.json --summary
          # Quarantine only a failed push on main. A fork PR can name its branch
          # main, so the push event is the trust boundary, not the branch name.
          if [ "$WORKFLOW_EVENT" = "push" ] && [ "$HEAD_BRANCH" = "main" ]; then
            while IFS=$'\t' read -r status _failures _runs test; do
              [ "$status" = "flaky" ] || continue
              # Each quarantine branch starts at the base ref; without the
              # detach, a second test in the same file inherits the first
              # branch and git refuses the checkout on the dirty file.
              git checkout --detach "origin/${{ github.event.repository.default_branch }}"
              scripts/ci/flaky.sh quarantine --test "$test" --apply \
                --seed "$FLAKY_SEED"
            done < triage/classification.tsv
          fi
      - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7
        if: always()
        with:
          name: flaky-history
          path: flaky-history.json
          if-no-files-found: ignore
```

The helper is inert until a maintainer adds `scripts/ci/` to the protected and
restore/clean lists and wires this workflow. Keep #80 open until that lands.
Quarantine PRs are opened for human review and never auto-merged.

## Performance tracker

`scripts/perf/perf.sh` measures release binary size, build time, startup,
optional RSS/frame time, LOC, and vendor size into `perf.json`. On a PR it
compares against the latest `main` artifact, posts a delta comment, and applies
`perf:regression` when size, build or startup grows more than 10%, size grows
by more than 5 MB, or the hard guard fails. Growth over 20%, or startup growth
over 100 ms, fails the perf job after the comment is posted; smaller changes
stay advisory. Budgets and the
workflow snippet live in [PERF.md](PERF.md).

```bash
scripts/perf/perf.sh compare --base base-perf.json --current perf.json \
  --bloat bloat.txt --output perf-comment.md
scripts/perf/perf.sh publish --repo arepresas/repterm --pr 83 --base base-perf.json \
  --current perf.json --bloat bloat.txt
```

Run `cargo bloat --release --crates -n 20` and `cargo bloat --release -n 5`,
then check `cargo tree -i <new-dep>` and `git diff --stat vendor/` before
suggesting a culprit. The read-only prompt is
[`scripts/perf/perf-prompt.md`](../scripts/perf/perf-prompt.md). The workflow
file is maintainer-owned because agents cannot edit `.github/workflows/*`; add
`agent-perf.yml` on PR and nightly `main` as shown in [PERF.md](PERF.md).

## Repro builder

Bug reports often arrive with a failing `cargo test` log but no version, OS,
`$SHELL`, or minimal steps. `scripts/repro/repro.sh` implements the repro gate
for #84, and `.github/workflows/agent-repro.yml` ships with the helper and runs
it. It parks the issue in `Backlog`, builds `repro/<issue>/repro.sh`, runs it
headlessly with `RUST_LOG=debug` and a bounded log, redacts every artifact, and
posts a `Repro attempt` comment with the last 200 log lines. Only `CONFIRMED`
with a failing collected script moves the issue to `Todo`; `NEEDS-INFO` and
`DUPLICATE` leave it in `Backlog` and apply `agent:needs-info`.

`agent:repro-confirmed` is the handoff between the two workflows: the helper
applies it before the status PATCH back to `Todo`, and `agent-todo` only claims
an issue in `Todo` when it either has no `bug` label or carries
`agent:repro-confirmed`. A `bug` that reaches `Todo` without the label is never
claimed, and a later attempt that is not confirmed removes the label again.

Run the pieces directly while tuning a repro:

```bash
scripts/repro/repro.sh prompt --issue 84 --body-file /tmp/issue-84.md
scripts/repro/repro.sh collect --issue 84 --script repro/84/repro.sh
scripts/repro/repro.sh comment --issue 84 --dir repro/84 --output /tmp/repro-comment.md
scripts/repro/repro.sh publish --issue 84 --dir repro/84 --dry-run
```

`run` wraps fetch, prompt, read-only agent, classification, collection, and
publish:

```bash
scripts/repro/repro.sh run --issue 84 --artifacts-url "$RUN_URL"
```

The repro agent uses a default-deny permission list: it may read, glob, and
grep; it may edit only `repro/<issue>/`; it has no shell permission at all.
Everything else, including network tools, cargo, subagents, and external
directories, is denied. Direct `.env` reads and globs are denied, and grep is
denied entirely because OpenCode treats a grep resource as a regular expression
rather than a path, so a path-based deny would not protect `.env` contents. The
`.env`/`.env.*` ignore rules protect those files from artifacts (`.env.example`
remains trackable).
The helper checks `git status` after
the agent and after the repro script, restores protected paths from the base
commit, and downgrades any attempt that touched tracked or protected files to
`NEEDS-INFO`. It parks only issues in `Todo` or an empty status, treats an
issue already in `Backlog` as parked, and skips an issue already claimed as
`In progress`/`In review`. The helper claims the same
`refs/agent-locks/issue-N` compare-and-swap ref as `agent-todo` before it parks
or publishes, so a status read followed by a PATCH cannot race a concurrent
claim. The repro script runs in a throwaway checkout at `HEAD` under a
bubblewrap sandbox that hides the helper process table, mounts the checkout
read-only, and has no network. Collection fails closed when bubblewrap is
unavailable, with or without credentials, instead of treating user namespaces
as a filesystem sandbox; `--allow-unsafe` is the explicit local-only opt-out
for maintainers tuning a repro on their own machine, never for CI or an
untrusted issue. The shared `--timeout` budget covers the agent and
collection together, per-file growth and the total host-visible work/artifact
size are monitored, the captured log is capped while the script runs, and every
file under `repro/<issue>/` passes through credential redaction before the
comment or upload, including early failure paths. The integrity manifests are
kept outside the writable sandbox and compared by the parent process; normal
Cargo `target/` and tool-cache output is excluded from the tracked-content check. A `CONFIRMED` verdict only reaches
`Todo` when the collected script exits non-zero and is not a timeout, kill, or
missing-tool exit, and includes expected/actual evidence. A collection failure
that comes from the environment rather than the bug (missing toolchain,
`cargo fetch`/dependency error such as cargo exit 101, or a no-space/file-size/
disk-quota condition including SIGXFSZ exit 153) downgrades to `NEEDS-INFO` and
never publishes `CONFIRMED`. The repro agent can
only edit `repro/<issue>/`, and the helper only adds or removes its own
`agent:needs-info` and `agent:repro-confirmed` labels, so it cannot erase a
concurrent agent-todo claim. It never pushes, commits, or opens a PR.

`scripts/repro/` and `.github/workflows/agent-repro.yml` are maintainer-owned
because `agent-todo` cannot edit `.github/workflows/*` or `scripts/repro/`.
The gate uses the built-in `Backlog` and `Todo` issue statuses; no custom
status option is required. The workflow ships in this repository and runs on:

- `issues` (`opened`, `reopened`, and `labeled` when the added label is `bug`);
- `workflow_dispatch` with an `issue` input, for a manual retry;
- a 15-minute schedule whose `dispatch` job polls open `bug` issues in `Todo`
  and dispatches the workflow once per issue.

Status changes emit no `issues` event, so the scheduled poll is what picks up
bugs that enter `Todo` after the report. Every path re-reads the issue through
the API and proceeds only when it still has the `bug` label, status `Todo`, and
no `agent:repro-confirmed` label, so a confirmed bug is not re-run while
`agent-todo` prepares to claim it.

The workflow parks the issue in `Backlog` right after the gate, before it
installs the Rust toolchain, the Cargo prefetch, or the OpenCode CLI, after
re-reading the status and only patching when it is still `Todo`; a status change
to `In progress` is therefore not overwritten. This narrows the transition race,
so a slow or failed install cannot leave a still-Todo issue for the poll to
redispatch.
A step that fails after the gate comments the run URL on the issue, so a failed
install is visible instead of silent; move the issue back to `Todo` to retry.
`scripts/repro/repro.sh run` treats `Backlog` as patchable and moves the issue
back to `Todo` only on `CONFIRMED`.

The workflow sets `permissions: {}` at the top. The repro job gets
`contents: write` for the `refs/agent-locks/issue-N` compare-and-swap,
`issues: write` for the comment and status transition, and `actions: read`; it
has no `pull-requests: write`, and the checkout uses
`persist-credentials: false`, so nothing pushes. The poll job gets only
`actions: write` and `issues: read`.

The runner installs the pinned Rust toolchain (`1.99.1`), prefetches with
`cargo fetch --locked`, and installs `bubblewrap` before collection. The
prefetch uses the job's `CARGO_HOME` under `HOME`, which is the registry path
the sandbox binds read-only. The sandbox uses `--unshare-all` and has no
network, so an unfetched registry would fail collection with a dependency error
instead of exercising the bug. Keep `OPENCODE_API_KEY` and `GH_TOKEN` scoped to
the helper step; the helper unsets `GH_TOKEN`, `GITHUB_TOKEN`, `AGENT_PAT`,
`TINYFISH_API_KEY`, and `ACTIONS_*` before the agent and the repro script run,
so never put those in a job-level `env`. `OPENCODE_API_KEY` does reach the agent
process because the model call requires it, and it is never written to
artifacts. Collection failures caused by the toolchain or dependency fetch
downgrade to `NEEDS-INFO` and never publish `CONFIRMED`.

## Commit titles

`agent-todo` must not keep producing the generic `fix: resolve issue N`.
`commitlint.config.js` only accepts the scopes listed in `CONTRIBUTING.md`,
so the helper maps the issue **Area** dropdown to a valid scope instead of
inventing an `issue-N` scope:

| Issue area | Scope |
| --- | --- |
| Tabs / PTY | `tabs` |
| Git and GitHub status bar | `git` |
| AI chat / LiteLLM | `llm` |
| Clipboard (OSC 52) | `app` |
| Shell setup | `shell` |
| Build / install | `ci` |
| Other | `app` |

Generate the title before committing:

```bash
scripts/agent/commit-title.sh \
  --issue 65 \
  --area "Build / install" \
  --title "[Feature]: Agent CI observability - labels, metrics, lock janitor, commitlint-safe messages"
# feat(ci): agent ci observability labels metrics lock janitor commitlint safe messages (#65)
```

The type is inferred from the issue title (`[Feature]` becomes `feat`, `[Bug]`
becomes `fix`) and can be overridden with `--type`. The subject is lower-cased,
stripped of punctuation and emoji, and truncated on a word boundary so the
whole header stays within the 100-character commitlint limit. Use the same
title for the PR title and the commit message.

## Lock hygiene

`agent-todo` claims each issue with a compare-and-swap ref under
`refs/agent-locks/issue-N` and steals it after the 70-minute stale-lock threshold (4200s). A run
that dies before bookkeeping can still leave a ref behind. The janitor is a
daily safety net with a 2-hour TTL:

```bash
# Inspect first; no writes.
scripts/agent/lock-janitor.sh --dry-run

# Release stale refs, comment on each issue, and optionally mark it stuck.
scripts/agent/lock-janitor.sh --mark-stuck
```

The script only matches `refs/agent-locks/issue-<number>`, compares the lock
commit date with the current time, deletes stale refs, resets the issue status
to `Todo`, and posts a comment with the lock age. An open issue that carries
the `needs-info` label keeps it out of the `Todo` queue, so a stale triage lock
cannot put it back into active work. The script exits non-zero if a ref could not be read
or released, so a red janitor job means manual inspection is needed.

An owner-managed daily schedule can call it like this (the workflow file is
protected from agent edits):

```yaml
name: agent-lock-janitor
on:
  schedule:
    - cron: '17 3 * * *'
  workflow_dispatch:
permissions:
  contents: write
  issues: write
jobs:
  janitor:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - env:
          GH_TOKEN: ${{ secrets.AGENT_PAT || secrets.GITHUB_TOKEN }}
        run: scripts/agent/lock-janitor.sh --mark-stuck
```

To clear one lock manually after checking the run is really gone:

```bash
gh api -X DELETE repos/arepresas/repterm/git/refs/agent-locks/issue-65
```

## Parallel workers and worktrees

Run at most two `agent-todo` workers. The CAS claim is what prevents two
workers from taking the same issue; parallelism must not replace it. Each
worker needs its own checkout so one agent cannot stage another agent's files:

```bash
git worktree add "/tmp/agent-worktrees/issue-65" origin/main
cd "/tmp/agent-worktrees/issue-65"
```

Use the existing branch name `agent/issue-N`, keep publishing serial, and
release the lock only after the PR exists or the run has failed. A second
worker may pick another Todo issue while the first is still validating.

## Review quality

The 4000-line diff cap truncates large PRs and hides files at the end of the
diff. Prefer per-file review: list changed files, review each file's hunk in
bounded chunks, and keep one summary comment. For inline findings, pipe the
review output through `reviewdog` with the PR diff as the filter, then post the
summary comment as today.

Do not lower the review quality bar for truncated input. If a file cannot fit
in one prompt, split it by hunk and state in the summary that it was reviewed
in parts. The verdict templates in `.github/agent-review/` remain the required
output format.

## Retriggering

- `agent-triage`: edit the issue to emit another `issues.edited` event, or use
  **Actions → agent-triage → Run workflow** with the issue number once the
  maintainer workflow with the `workflow_dispatch` input above is wired. Re-run
  `scripts/agent/triage.sh run --issue N --skip-agent` locally (or with
  `--dry-run`) to inspect the deterministic decision.
- `agent-repro`: use **Actions → agent-repro → Run workflow** with the issue
  number. The workflow's own 15-minute poll dispatches it automatically for
  `bug` issues in `Todo`, so a manual run is only for a retry. Re-run
  `scripts/repro/repro.sh run --issue N --artifacts-url URL` directly to test
  prompt or redaction changes.
- `agent-secfix`: use **Actions → agent-secfix → Run workflow** with `crate`,
  `advisory`, and required `issue` once the maintainer workflow above is
  wired. Re-run `scripts/agent/secfix.sh run --issue N --crate CRATE
  --advisory RUSTSEC-YYYY-NNNN --dry-run` locally to inspect the PR body; this
  still runs `cargo update` and leaves `Cargo.lock` modified in the caller's
  checkout. A `needs-human` plan is not retried automatically; a human lands
  the migration and then the audit workflow calls `close-fixed`.
- `agent-perf`: use **Actions → agent-perf → Run workflow**, or re-run the
  `scripts/perf/perf.sh measure` and `publish` commands locally with the latest
  `main` artifact as `--base`. Nightly `main` refreshes the trend.
- `agent-docsync`: once the maintainer lands the workflow, re-run the PR
  workflow. Until then run `scripts/check-docs.sh` locally and add the missing
  README, sample settings, or security docs before pushing. The check is also
  part of `cargo test`.
- `agent-todo`: use **Actions → agent-todo → Run workflow**
  (`workflow_dispatch`). It also runs every 15 minutes, fires on newly opened
  or reopened issues, and polls `Todo` status each run. Once the maintainer
  wiring above is applied, failures are attempted automatically up to
  `MAX_TODO_ATTEMPTS` (default 3) through `scripts/agent/todo-retry.sh`; at the
  cap the issue is marked `agent:stuck` with a needs-human comment. To retry one
  issue manually after that, set its status back to `Todo`, remove any stale
  lock with the janitor, clear `agent:failed`/`agent:stuck`, re-add
  `agent:repro-confirmed` for `bug` issues if it is missing, and delete the
  `<!-- agent-todo-failed -->` comments (or raise `MAX_TODO_ATTEMPTS` above
  the recorded count + 1) so the next attempt is below the cap.
- `agent-todo` schedule reliability: GitHub starts `schedule` runs
  best-effort and has been observed to drop most 15-minute slots (issue
  #103), so the cron is a backstop, not a guarantee. For a strict cadence,
  run an external cron that dispatches the workflow, e.g. every 15 minutes:
  `gh workflow run agent-todo.yml --repo arepresas/repterm` with a token
  that has `actions: write` on the repository. Never put a literal token or
  a realistic-looking token placeholder in the repo: the todo workflow fails
  any run that stages a credential-like string.
- `agent-review`: use **Actions → agent-review → Run workflow** and pass the PR
  number, push a new commit to any PR, or comment `/review` to force a re-run.
  Automatic review starts from `agent-review-request` on `pull_request`; the
  secret-bearing review runs from the default branch via `workflow_run` and
  resolves the PR from trusted workflow metadata.
- `agent-fix-review`: use **Actions → agent-fix-review → Run workflow** with a
  PR number and `max_attempts` (1-5), or comment exactly `/fix-review` on the
  PR as an owner, member, or collaborator. A read-only resolve job downloads the
  trusted `agent-review-result`, then the fix job runs under a per-PR concurrency
  group. The global cap is five commits matching
  `fix(ci): code-review pr-N attempt-N`.
- Post-merge smoke test for the review split: open a fork PR, approve the pending
  `agent-review-request` run if GitHub asks, then confirm `agent-review` resolves
  that PR and SHA and posts a review without checking out the fork. The automatic
  `workflow_run` path cannot be exercised from the PR branch because
  `workflow_run` always uses the default-branch workflow.

## Secret rotation

### `AGENT_PAT`

`AGENT_PAT` is a fine-grained personal access token scoped to
`arepresas/repterm` with Contents, Pull requests, Issues, and Actions
read/write. It is
used only for publishing agent PRs and pushes that must trigger downstream CI.

1. Create the replacement token with the same fine-grained scopes and a short
   expiry.
2. Update the repository secret `AGENT_PAT`.
3. Run one `agent-todo` or `agent-fix-review` publish to confirm the token can
   push and open or comment on a PR.
4. Revoke the old token.

Never commit a token. If `AGENT_PAT` is unset, the workflow warns and falls
back to `GITHUB_TOKEN`; PRs created with that fallback do not trigger
downstream workflows and need manual approval.

### `TINYFISH_API_KEY`

The key is loaded only into the review step and passed to the local TinyFish MCP
proxy through its environment. The proxy necessarily keeps the key in its own
process environment while it runs, so treat the process table as key-bearing.

1. Create a replacement key in the TinyFish dashboard.
2. Update the repository secret `TINYFISH_API_KEY`.
3. Run `agent-review` on a small PR and confirm the MCP smoke test passes.
4. Revoke the old key.

Rotate immediately if a key appears in logs, a diff, or a public process list.
The agent itself runs without `TINYFISH_API_KEY` and `GH_TOKEN`; do not move
either into the agent config.

### `OPENCODE_API_KEY`

`OPENCODE_API_KEY` is used by `agent-triage`, `agent-review`, `agent-todo`, and
`agent-fix-review`. Use the same update-then-revoke sequence. The agent model runs
through `OPENCODE_API_KEY`; run PR-controlled cargo gates with
`env -u OPENCODE_API_KEY -u GH_TOKEN`, as `agent-fix-review` does. Rotate the key
if any of those workflows can be made to expose it. Untrusted fork PR workflow
changes run unprivileged; if that boundary is bypassed, rotate this key together
with `TINYFISH_API_KEY` and `AGENT_PAT` and review recent writes for unauthorized
activity.

## Troubleshooting

| Symptom | Check | Action |
| --- | --- | --- |
| Issue stays in `Backlog` after triage | Agent triage comment and `needs-info` label | Fill the missing template fields, then let the repro gate or a maintainer move it to `Todo`; triage never sets `Todo` |
| Duplicate link looks wrong | `duplicate` label and the triage similarity scores | Remove the label and correct the comment; no issue was closed automatically |
| Bug stays in `Backlog` | `Repro attempt` comment and `agent:needs-info` label | Answer the questions or mark the duplicate, then set status `Todo` to retry |
| Repro comment contains a secret | Artifact log and redaction patterns | Rotate the credential, remove the artifact, and extend `redact_stream` |
| Perf job is red | `perf:regression` comment and `perf.json` artifact | Fix growth over 20% or startup growth over 100 ms, or document an accepted budget change |
| No perf baseline on a PR | Latest successful `main` run and `perf` artifact | Land one nightly run, then re-run the PR job |
| Issue stays `In progress` | `refs/agent-locks/issue-N`, workflow run log | Run the janitor dry-run; if the run is gone, release and set `Todo` |
| Secfix PR is draft with `needs-human` | Report `Migration plan`, `cargo tree -i` path, and advisory state | Land the migration or upgrade the parent dependency; remove the ignore only after the upgraded tree no longer contains the advisory, because an ignored id can never make the audit prove the fix |
| Secfix report says no lock change | `cargo update -p` log and the after-audit | The crate has no patched release; use the reverse dependency path to upgrade or replace the parent, then re-run `prepare` |
| Issue keeps being skipped | Lock age and `agent:stuck` label | Wait for TTL or release the stale lock manually |
| Agent PR has no labels | Bookkeeping step did not run | Run `scripts/agent/labels.sh apply N "In review"` |
| No timing summary | Validation stopped before metrics | Fix the failing gate, then rerun; summary is best-effort |
| Docs drift check fails | `scripts/check-docs.sh` output | Add the missing Controls row, Settings key/default/sample entry, or `SECURITY-AGENT.md` decision row |
| Commitlint rejects the title | Scope not in `CONTRIBUTING.md` | Regenerate with `scripts/agent/commit-title.sh` |
| Large PR review is partial | Diff cap or truncated file | Use per-file/hunk review and note it in the summary |
| `/fix-review` does nothing | Author association or fork PR | Use `workflow_dispatch` on a same-repo PR, or ask a maintainer |
| Review skipped entirely | `TINYFISH_API_KEY` unset or Dependabot actor | Set the secret; Dependabot PRs intentionally skip automatic review, use `/review` as a collaborator |
| Fork PR review is pending | GitHub approval for first-time contributor workflow runs | Approve the `agent-review-request` run; the trusted review follows automatically |
| Review does not run after a push | PR has a merge conflict | Resolve the conflict, approve a pending first-time-contributor run, or post `/review` as a collaborator |
| Flaky triage says no JUnit files | `ci` did not upload the test log or the rerun failed to start | Upload `test.log`, then re-run `scripts/ci/flaky.sh run`; do not replace it with a blind retry |
| Flaky test issue already exists | Open `flaky-test:` issues with the `flaky` label | Reuse it; the helper does not open duplicates |
| Quarantine PR is missing | `scripts/ci/flaky.sh quarantine` ran without `--apply` | Re-run with `--apply` and confirm `AGENT_PAT`/`contents: write` access |

When in doubt, prefer leaving the lock in place and asking a human over
stealing active work. A released lock only removes the compare-and-swap guard;
the janitor also resets the issue status to `Todo` so the next scheduled run
can claim it.
