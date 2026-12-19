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

Run the CI gates locally before opening a PR, plus the nextest smoke test:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo nextest run
cargo test
cargo build
scripts/check-docs.sh
```

The toolchain is pinned in `rust-toolchain.toml` (1.99.1 with rustfmt and clippy).
`cargo test` also runs `scripts/agent/tests/run.sh`,
`scripts/ci/tests/run.sh`, `scripts/ci/flaky-tests/run.sh` (Linux only),
`scripts/docs/tests/run.sh`, `scripts/perf/tests/run.sh`,
`scripts/repro/tests/run.sh`, and `scripts/release/tests/run.sh`, which exercise
the helper scripts and run `shellcheck` when it is installed.
`scripts/check-docs.sh` also runs inside that test suite, so a Settings key,
Controls row, or agent security doc that drifts from code fails CI.

## Supply chain

Dependency policy, workflow auditing, and release artifacts are configured in
`deny.toml`, `codeql-config.yml`, `zizmor.yml`, `typos.toml`, and
`.markdownlint-cli2.jsonc`. Run the optional gates before a dependency or
release change:

```bash
cargo deny check
cargo audit
# Blocking zizmor gate; drop --min-severity=high for the full report.
zizmor --persona=auditor --min-severity=high .github/workflows
typos
markdownlint-cli2 "**/*.md"
```

`scripts/ci/audit-report.sh` renders a RUSTSEC advisory with the affected crate,
CVSS, and the `cargo update -p` fix. `scripts/release/sbom.sh` writes a
`*.sbom.json` next to a release asset, and `scripts/release/sign.sh` creates and
verifies detached `.asc` signatures. The workflow jobs that run these checks are
maintainer-owned because agents cannot edit `.github/workflows/*`; see
[docs/SUPPLY-CHAIN.md](docs/SUPPLY-CHAIN.md) for the required jobs, signing
steps, and Dependabot auto-merge wiring.

## E2E tests

Layer 1 integration tests (`tests/tabs_e2e.rs`, `tests/session_restore.rs`) use
real shell PTYs through `Tabs`/`TerminalBackend` (including a write-and-read
round-trip) but no window; they run in the normal `cargo test` above.
`tests/session_restore.rs` points `XDG_DATA_HOME` at a temporary directory.

Layer 2 tests in `tests/e2e.rs` are `#[ignore]`d so local runs stay fast and
display-free. Run them explicitly with a virtual display:

```bash
REPTERM_E2E=1 xvfb-run -a cargo test --test e2e -- --ignored
```

They use `assert_cmd` + `predicates` for the built binary/CLI, `libc` for
the interactive PTY round-trip, and `tempfile` for throwaway directories. The
coverage gate intentionally does not include these tests. CI runs this suite in a non-required `e2e` job (xvfb + `REPTERM_E2E=1`);
the GUI smoke may skip when the runner cannot create a wgpu surface.

## Flaky tests

Never treat a flaky test as a code bug or start a `fix(ci)` retry loop. A retry
loop hides the flake, burns CI minutes, and makes `agent-fix-review` edit code
that is not broken. Use the flaky protocol instead:

1. Rerun the failed tests three times with nextest and keep the JUnit output:
   `scripts/ci/flaky.sh rerun --failed-tests failed.txt --junit-dir junit`.
2. Classify the reruns. A test that fails every round is **deterministic** and
   is a real failure. A test that fails only some rounds is **flaky**, as is
   a test that fails an attempt and passes on retry. A test that passes
   every rerun with no failed attempt is **not-reproduced** and is not
   quarantined.
   `cargo nextest run --retries 3` alone is not a diagnosis: it hides
   the difference.
3. On a pull request, `scripts/ci/flaky.sh comment` posts the classification,
   the failing seed, a redacted log slice, and a `RUST_BACKTRACE=1` repro
   command. Only deterministic failures should reach `agent-fix-review`.
4. On `main`, a flaky test gets a `flaky-test: <name>` issue with the `flaky`
   label. The quarantine PR adds `#[ignore]` plus a `TODO(#N)` link, references
   the issue, and is labeled `agent:quarantine`; a human merges it. The test
   keeps its signal and history instead of disappearing.
5. Remove the `#[ignore]` only after the race is fixed. Record all outcomes in
   `flaky-history.json` and keep the flaky rate below 5%; the workflow summary
   renders the trend and the `flaky: N open` badge.

The helper is `scripts/ci/flaky.sh`; activation still needs the
maintainer-owned `agent-flaky.yml` workflow (agents cannot edit
`.github/workflows/*`), the `scripts/ci/` protected/restore wiring, and the
`ci` job's `test.log` upload. The exact wiring and workflow snippet live in
[docs/AGENTS-OPS.md](docs/AGENTS-OPS.md).

## Coverage

Install the optional local tools once:

```bash
cargo install cargo-nextest --locked
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --locked
```

`cargo nextest run` uses the configuration in `.config/nextest.toml`; the
`ci` profile disables fail-fast for the coverage gate:

```bash
cargo nextest run --profile ci
```

Run the coverage gate with:

```bash
scripts/coverage.sh
```

It runs `NEXTEST_PROFILE=ci cargo llvm-cov nextest --workspace --lcov --output-path lcov.info`
and fails when line coverage for the critical domain modules
(`crates/repterm-core/src/tools.rs`, `crates/repterm-core/src/llm.rs`,
`crates/repterm-core/src/gitinfo.rs`, `crates/repterm-core/src/exec.rs`,
`src/persistence.rs`, `src/workflows.rs`, and
`crates/repterm-core/src/blocks.rs`) is below the current threshold.
(Do not pass `--profile ci` to `cargo llvm-cov`: it selects the Cargo profile,
not the nextest one.)
The threshold starts at 70% at 0.5.0 and ratchets by +2% per minor release
until it reaches 85% (76% at 0.8.0). Add targeted policy, persistence, parsing,
or bookmark tests when a release raises the bar; do not weaken the gate for
GUI-only or E2E code. Coverage is still collected for the whole workspace, but
display-dependent GUI modules and the ignored E2E suite stay outside the gate.

Line coverage recorded when the scope was expanded in #156 (0.8.0):

| Module | Line coverage |
| --- | --- |
| `crates/repterm-core/src/exec.rs` | 95.7% (786/821) |
| `src/persistence.rs` | 96.3% (591/614) |
| `src/workflows.rs` | 88.9% (1118/1258) |
| `crates/repterm-core/src/blocks.rs` | 99.3% (602/606) |
| Enforced scope (seven modules) | 89.1% (6018/6754) |

Override the threshold locally with `COVERAGE_THRESHOLD=...`. Override
`COVERAGE_SCOPE` to inspect a narrower or wider set of files. The full workspace
report is written to `lcov.info` for browsing and future expansion, and the
script prints a per-module breakdown for the enforced scope.
To browse the report interactively:

```bash
cargo llvm-cov report --open
```

## Pull requests

Use the repository PR template. `main` requires the original seven checks (`ci / fmt`, `ci / clippy`, `ci / test`, `ci / build`, `ci / coverage`, `ci / actionlint`, `commitlint / lint`) plus the supply-chain jobs once they are required. The `ci / coverage` job was added by a maintainer because it required `.github/workflows` access and now runs on PRs. No approval is required. Direct pushes to `main` are blocked for non-admins; admins can bypass protection and force a merge with failing checks via `gh pr merge --admin`.

Dependabot opens weekly grouped updates for Cargo and GitHub Actions. It does not
auto-merge; [docs/SUPPLY-CHAIN.md](docs/SUPPLY-CHAIN.md) shows the patch-only
auto-merge wiring that waits for the required checks.

A weekly `cargo audit` job runs outside the PR gate and opens a `security` issue
on failure. `scripts/ci/audit-report.sh` turns `cargo audit --json` into the
issue body: RUSTSEC ID, affected crate and version, CVSS, patched range, and the
`cargo update -p <crate>` fix command.

## Agent workflow token

The `agent-todo` workflow uses `GITHUB_TOKEN` for checkout, CLI setup, and issue bookkeeping during resolve; the agent process runs with `GH_TOKEN` unset. Publishing agent PRs uses `AGENT_PAT` (or its fallback) only in the publish step, covering push, PR creation, and close-out bookkeeping.

Configure `AGENT_PAT` as a fine-grained personal access token scoped to `arepresas/repterm` with:

- Contents: Read and write
- Pull requests: Read and write
- Issues: Read and write
- Actions: Read (artifact download and run history for triage/report jobs)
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
Dependabot PRs skip the job (`github.actor != 'dependabot[bot]'`) to avoid spending
review runs on dependency bumps; a `workflow_run` executes from the default branch
with Actions secrets. Automatic review runs after the unprivileged
`agent-review-request` workflow completes; the secret-bearing review runs from the
default branch via `workflow_run`, resolves the PR from trusted workflow metadata,
and fetches the diff itself. Fork PRs are reviewed automatically after GitHub approves
their `pull_request` run; collaborators can still post `/review` to force a re-run.

Security model: untrusted fork PR code and fork-controlled workflow files never execute
with `TINYFISH_API_KEY`, `OPENCODE_API_KEY`, or the write-scoped `GITHUB_TOKEN`. The
request workflow passes no data; it only provides the trusted event boundary. The
review workflow checks out the default branch, resolves the PR from the triggering
workflow's repository and branch, verifies the resolved head SHA, treats the fetched
diff as data, and posts the comment from a separate step. The trusted review target
artifact is published only after a non-empty review, and `agent-fix-review` resolves
it in a read-only job before serializing auto-fix per PR. Automatic review is
advisory, not a required check: a PR that removes or renames
`agent-review-request.yml` skips it, and `/review` remains available. Rollback: revert
the workflow split; automatic review stops until a trusted trigger is restored.

Rotate `TINYFISH_API_KEY` and `OPENCODE_API_KEY` if they are exposed. Never commit a
key.

## Agent fix-review loop

`agent-fix-review` auto-fixes important review findings on same-repo PRs only. Fork PRs are a no-op. Human reviews from outside collaborators are ignored.

- Triggers: successful `agent-review` run, `workflow_dispatch`, or an exact `/fix-review` comment from `OWNER`, `MEMBER`, or `COLLABORATOR`.
- Manual commands from the PR conversation tab (no custom PR button exists in GitHub): `/review` to re-run `agent-review`, `/fix-review` to run `agent-fix-review`. Both require `OWNER`, `MEMBER`, or `COLLABORATOR` association.
- Sources: last `## Automated Code Review` comment plus human PR reviews (`CHANGES_REQUESTED` / `COMMENTED`, last 10) plus inline review comments (last 20), all filtered to collaborators only. Skip-if-approve only applies when automated review approves and no human findings exist.
- Cap: global max 5 commits matching `fix(ci): code-review pr-N attempt-N`. One push per run; the next review owns the next attempt.
- Push uses `AGENT_PAT` so downstream CI runs. `GITHUB_TOKEN` fallback does not trigger workflows.
- Human review required. No auto-merge.

## Agent operations

The agent runbook covers status labels, timing metrics, commitlint-safe commit
titles, the stale-lock janitor, parallel worktrees, retriggering, and secret
rotation: [docs/AGENTS-OPS.md](docs/AGENTS-OPS.md).

Use `scripts/agent/commit-title.sh` to build a `type(scope): subject` title
from an issue, `scripts/agent/labels.sh` for `agent:*` labels,
`scripts/agent/lock-janitor.sh` for stale `refs/agent-locks/issue-N` refs, and
`scripts/agent/triage.sh` for the read-only intake gate that applies
`area:*`, `needs-info`, `duplicate`, and `security` labels without closing an
issue.
Use `scripts/agent/secfix.sh` to turn a RUSTSEC advisory into a tested
`Cargo.lock` fix or a `needs-human` migration plan; the workflow that schedules
it is maintainer-owned (see [docs/AGENTS-OPS.md](docs/AGENTS-OPS.md)).

## Releases

Releases come from `main`. Do not create tags by hand.

`release-please` opens a Release PR when releasable commits (`feat`, `fix`, or breaking) land on `main`. That PR bumps `Cargo.toml`, updates `CHANGELOG.md` and `Cargo.lock`, and is titled `chore(release): release X.Y.Z`. Merge it yourself. Nothing is tagged or published until that merge.

Run the release readiness checks and follow the five-step runbook in [docs/RELEASING.md](docs/RELEASING.md) before merging the Release PR.

While the version is below `1.0.0`, `feat` bumps minor, `fix` bumps patch, and a breaking change bumps minor. Only stable `vX.Y.Z` releases are published.

Merging the Release PR makes the same workflow build Linux, macOS and Windows binaries and upload them, with `README`, `LICENSE` and `SHA256SUMS`, to the GitHub Release. It does not publish to crates.io.
