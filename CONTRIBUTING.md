# Contributing

## Commits

Use Conventional Commits, no emoji:

```text
type(scope): subject
```

Types: `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`.

Scopes: `app`, `chat`, `tools`, `llm`, `shell`, `tabs`, `git`, `ci`, `deps`, `docs`, `test`, `release`. Scope is optional. Header limit is 100 characters.

Examples:

```text
feat(tools): add scoped file reads
fix(shell): keep bang prompts out of zsh expansion
ci: add release workflow
```

`commitlint` checks PR titles and commit messages in CI.

## Local checks

Run the same gates as CI before opening a PR:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
```

The toolchain is pinned in `rust-toolchain.toml` (1.99.1 with rustfmt and clippy).
`cargo test` also runs `scripts/agent/tests/run.sh`, which exercises the agent
helpers and runs `shellcheck` when it is installed.

## Pull requests

Use the repository PR template. `main` requires all six checks (`ci / fmt`, `ci / clippy`, `ci / test`, `ci / build`, `ci / actionlint`, `commitlint / lint`). No approval is required. Direct pushes to `main` are blocked for non-admins; admins can bypass protection and force a merge with failing checks via `gh pr merge --admin`.

Dependabot opens weekly grouped updates for Cargo and GitHub Actions. It does not auto-merge.

A weekly `cargo audit` job runs outside the PR gate and opens a `security` issue on failure.

## Agent workflow token

The `agent-todo` workflow uses `GITHUB_TOKEN` for checkout, CLI setup, and issue bookkeeping during resolve; the agent process runs with `GH_TOKEN` unset. Publishing agent PRs uses `AGENT_PAT` (or its fallback) only in the publish step, covering push, PR creation, and close-out bookkeeping.

Configure `AGENT_PAT` as a fine-grained personal access token scoped to `arepresas/repterm` with:

- Contents: Read and write
- Pull requests: Read and write
- Issues: Read and write
- No Workflows, admin, or organization-wide access

Use a short expiry and rotate before it expires. When the secret is unset, the workflow warns and falls back to `GITHUB_TOKEN`; PRs created with that token do not trigger downstream workflows and need manual approval.

`agent-review` uses `TINYFISH_API_KEY` as a repository secret for the TinyFish MCP server.
The key is loaded only in the review step environment: it starts a pinned local
`tinyfish-mcp` proxy (documented headless path, key via env, never in config or diff)
with an allowlist environment (`PATH`, `HOME`, key only), then the step shell unsets
`TINYFISH_API_KEY` and `GH_TOKEN` before the agent runs.
The proxy process necessarily retains the key in its own environment while it runs,
so treat the job's process table as key-bearing and rotate the key if it leaks.
Checkout uses `persist-credentials: false`, secrets are scoped per step, the agent
itself gets no shell access, and the review comment posts from a separate step
without the key.
Dependabot PRs skip the job (`github.actor != 'dependabot[bot]'`) because Dependabot
runs never receive Actions secrets. Automatic review runs on same-repo PRs only;
fork PRs need an exact `/review` from a collaborator, which runs from the default
branch with secrets. PRs with merge conflicts do not produce `pull_request` runs,
so resolve the conflict to retrigger automatic review.

Security tradeoff: `agent-review` uses the `pull_request` event, so GitHub runs the
workflow definition from the PR merge commit. A same-repo PR can therefore change
the review steps and run them with `TINYFISH_API_KEY`, `OPENCODE_API_KEY`, the
write-scoped `GITHUB_TOKEN`, and any other repository secret the workflow can
reference; the same-repo check is not a security boundary against writers.
**Merge decision:** maintainers accept this because write access to a same-repo
branch already implies maintainer trust. If that trust is not acceptable, do not
merge this change; move the secret-bearing review into a trusted `workflow_run`
workflow (the `agent-fix-review` pattern) or restore `pull_request_target` where
Actions policy allows. To roll back, revert the workflow change; automatic review
then stops until a trusted trigger is restored.

Blast radius and rotation:

- `TINYFISH_API_KEY` grants access to the TinyFish account.
- `OPENCODE_API_KEY` is shared by `agent-review`, `agent-todo`, and
  `agent-fix-review`, so all three workflows are affected.
- The write-scoped `GITHUB_TOKEN` can modify PRs and issues until the job ends;
  revoke any long-lived token it could have read.
- Any other repository secret, including `AGENT_PAT`, is reachable from modified
  workflow code.

Rotate every exposed long-lived key (`TINYFISH_API_KEY`, `OPENCODE_API_KEY`, and
`AGENT_PAT`) and review recent writes for unauthorized activity. Never commit a
key.

## Agent fix-review loop

`agent-fix-review` auto-fixes important review findings on same-repo PRs only. Fork PRs are a no-op. Human reviews from outside collaborators are ignored.

- Triggers: successful `agent-review` run, `workflow_dispatch`, or an exact `/fix-review` comment from `OWNER`, `MEMBER`, or `COLLABORATOR`.
- Manual commands from the PR conversation tab (no custom PR button exists in GitHub): `/review` to re-run `agent-review`, `/fix-review` to run `agent-fix-review`. Both require `OWNER`, `MEMBER`, or `COLLABORATOR` association.
- Sources: last `## Automated Code Review` comment plus human PR reviews (`CHANGES_REQUESTED` / `COMMENTED`, last 10) plus inline review comments (last 20), all filtered to collaborators only. Skip-if-approve only applies when automated review approves and no human findings exist.
- Cap: global max 3 commits matching `fix(ci): code-review pr-N attempt-N`. One push per run; the next review owns the next attempt.
- Push uses `AGENT_PAT` so downstream CI runs. `GITHUB_TOKEN` fallback does not trigger workflows.
- Human review required. No auto-merge.

## Agent operations

The agent runbook covers status labels, timing metrics, commitlint-safe commit
titles, the stale-lock janitor, parallel worktrees, retriggering, and secret
rotation: [docs/AGENTS-OPS.md](docs/AGENTS-OPS.md).

Use `scripts/agent/commit-title.sh` to build a `type(scope): subject` title
from an issue, `scripts/agent/labels.sh` for `agent:*` labels, and
`scripts/agent/lock-janitor.sh` for stale `refs/agent-locks/issue-N` refs.

## Releases

Releases come from `main`. Do not create tags by hand.

`release-please` opens a Release PR when releasable commits (`feat`, `fix`, or breaking) land on `main`. That PR bumps `Cargo.toml`, updates `CHANGELOG.md` and `Cargo.lock`, and is titled `chore(release): release X.Y.Z`. Merge it yourself. Nothing is tagged or published until that merge.

While the version is below `1.0.0`, `feat` bumps minor, `fix` bumps patch, and a breaking change bumps minor. Only stable `vX.Y.Z` releases are published.

Merging the Release PR makes the same workflow build Linux, macOS and Windows binaries and upload them, with `README`, `LICENSE` and `SHA256SUMS`, to the GitHub Release. It does not publish to crates.io.
