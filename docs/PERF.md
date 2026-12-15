# Performance budgets and tracking

This change adds the helper that measures, compares, and reports release
artifact performance: [`scripts/perf/perf.sh`](../scripts/perf/perf.sh).
[`.github/workflows/agent-perf.yml`](../.github/workflows/agent-perf.yml) runs it
on every pull request and nightly on `main`. Same-repo PRs get the delta
comment and `perf:regression` label from the `publish` job. Fork PRs cannot
write with `GITHUB_TOKEN`, so the hard gate runs in the read-only `measure`
job and [`.github/workflows/agent-perf-comment.yml`](../.github/workflows/agent-perf-comment.yml)
posts the comment from a trusted `workflow_run`.

## Budgets

| Metric | Budget | Why |
| --- | --- | --- |
| Release binary size | **< 25 MB** | Keeps the `.deb`/archive download small and catches dependency bloat. |
| Startup on Linux | **< 800 ms** | Process smoke (`repterm --help`); first-frame probes are not wired yet. |
| Frame time with 10k lines | **<= 16.7 ms** | 60 fps while scrolling a 10,000-line scrollback. |
| Build time | advisory budget; > 20% growth fails | Catches a large new crate or generated code, but CI hardware varies. |
| Peak RSS | advisory | Optional `--memory-kb` value; `/proc/self` sampling is not wired yet. |
| LOC and vendor size | advisory | A large jump is a signal, not a failure on its own. |

Budgets are documented targets. CI fails the perf job only for the regression
guard below so a noisy runner does not turn every PR red.

## Thresholds

| Signal | Threshold | Effect |
| --- | --- | --- |
| `perf:regression` label | size, build or startup growth **> 10%**, size **> 5 MB**, or any hard failure | Adds the label and the delta/bloat comment. |
| Hard job failure | size, build or startup growth **> 20%**, or startup **growth > 100 ms** | Posts the same comment, then fails the perf job. |
| Noise floor | **< 10%** and **< 5 MB** | Advisory only; the job stays green. |

A regression below 20% is intentionally advisory. The comment and label make it
visible without blocking on ordinary jitter. A budget overrun is reported as a
warning even when the delta from the base is small.

## Local usage

```bash
# Build release, measure, and write perf.json.
scripts/perf/perf.sh measure --output perf.json

# Reuse an existing binary or override a measurement (handy in tests/CI).
scripts/perf/perf.sh measure --skip-build --binary target/release/repterm \
  --build-seconds 42 --startup-ms 180 --memory-kb 120000 --frame-ms 12.5

# Compare the current run with a saved base. Exits non-zero only on a hard
# regression; print the Markdown comment to stdout or a file.
scripts/perf/perf.sh compare --base base-perf.json --current perf.json
scripts/perf/perf.sh compare --base base-perf.json --current perf.json \
  --bloat bloat.txt --output perf-comment.md

# Turn perf.json into github-action-benchmark customSmallerIsBetter input.
scripts/perf/perf.sh trend --input perf.json --output benchmark.json

# Render the read-only culprit prompt for an agent.
scripts/perf/perf.sh prompt --base base-perf.json --current perf.json \
  --output perf-prompt.md
```

`publish` posts the same comment and applies/removes the `perf:regression`
label with `gh`:

```bash
scripts/perf/perf.sh publish --repo arepresas/repterm --pr 83 --base base-perf.json \
  --current perf.json --bloat bloat.txt
```

Use `--dry-run` to inspect the comment, label decision, and gate without
network access. Artifacts and local measurements are git-ignored (`perf/`,
`perf.json`, `base-perf.json`, `benchmark.json`, `perf-comment.md`,
`perf-prompt.md`, `bloat.txt`, `measured/`, `baseline/`).

The comment summary follows the issue format, for example:

```text
Size +2.3MB (+4.0%), build +18.0 s, startup +40ms.
```

## `perf.json`

`measure` writes one JSON object with the following fields. Missing values are
`null`, so a partial run still compares and a new metric can be added without
rewriting old artifacts.

| Field | Meaning |
| --- | --- |
| `binary_bytes` | `target/release/repterm` size. |
| `build_seconds` | Wall-clock `cargo build --release --timings` duration. |
| `startup_ms` | Headless `repterm --help` process startup. |
| `memory_kb` | Optional `/proc/self` RSS sample. |
| `frame_ms` | Optional 10k-line scrollback frame time from a harness. |
| `loc` | Rust code lines from `tokei`, when installed. |
| `vendor_bytes` | Total size of `vendor/`. |
| `cargo_timings` | Path to the generated Cargo timing HTML report. |
| `commit`, `ref`, `timestamp`, `platform`, `profile` | Provenance. |

Cargo's `--timings` report is HTML, not JSON. The helper records the report path
as an artifact and the measured wall-clock build time in `build_seconds`; CI can
upload the HTML next to `perf.json`.

## Workflow wiring

The live workflow is
[`.github/workflows/agent-perf.yml`](../.github/workflows/agent-perf.yml). The
shape below is the contract it implements. `measure` restores `scripts/perf/`
from the base SHA when that helper already exists, so a pull request cannot
replace the comparator. The first landing, before `main` has the helper, measures
with the PR copy under a read-only token. `measure` also runs `perf.sh compare`
when a `main` baseline artifact exists, so fork PRs still hit the >20% hard
gate. `publish` writes the comment and label only for same-repo PRs. Fork
comments are posted by the trusted
[`agent-perf-comment`](../.github/workflows/agent-perf-comment.yml) workflow.

```yaml
name: agent-perf

on:
  pull_request:
  schedule:
    - cron: '17 4 * * *'
  workflow_dispatch:

permissions:
  contents: read

concurrency:
  group: agent-perf-${{ github.ref }}
  cancel-in-progress: true

jobs:
  measure:
    runs-on: ubuntu-latest
    timeout-minutes: 45
    permissions:
      contents: read
      actions: read
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          fetch-depth: 0
          persist-credentials: false
      - name: Restore trusted perf helper
        if: github.event_name == 'pull_request'
        run: |
          set -euo pipefail
          base="${{ github.event.pull_request.base.sha }}"
          if git cat-file -e "${base}:scripts/perf/perf.sh"; then
            git checkout "$base" -- scripts/perf/
          else
            echo "Base has no perf helper yet; measuring with the PR copy."
          fi
      - uses: dtolnay/rust-toolchain@39008827e6b4319a349e9a42dfc90579dd25f1ca # stable
        with:
          toolchain: 1.99.1
      - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2
      - name: Measure
        run: |
          cargo install tokei cargo-bloat --locked || true
          scripts/perf/perf.sh measure --output perf.json
      - name: Bloat symbols
        if: github.event_name == 'pull_request'
        run: cargo bloat --release -n 5 > bloat.txt 2>/dev/null || true
      - name: Hard gate against main baseline
        if: github.event_name == 'pull_request'
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          set -euo pipefail
          baseline_dir="$(mktemp -d)"
          run_id="$(gh run list --workflow agent-perf.yml --branch main \
            --status success --limit 1 --json databaseId \
            --jq '.[0].databaseId // empty' || true)"
          if [ -n "$run_id" ] && gh run download "$run_id" -n perf -D "$baseline_dir"; then
            scripts/perf/perf.sh compare \
              --base "$baseline_dir/perf.json" --current perf.json --bloat bloat.txt
          else
            echo "No main baseline yet; hard gate skipped."
          fi
      - name: Upload perf artifact
        if: always()
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7
        with:
          name: perf
          path: |
            perf.json
            bloat.txt
            target/cargo-timings/*.html
          if-no-files-found: ignore

  publish:
    if: >-
      !cancelled() &&
      github.event_name == 'pull_request' &&
      github.event.pull_request.head.repo.full_name == github.repository
    needs: measure
    runs-on: ubuntu-latest
    permissions:
      actions: read
      contents: read
      pull-requests: write
      issues: write
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          fetch-depth: 0
          persist-credentials: false
          ref: ${{ github.event.pull_request.base.sha }}
      - name: Download measurements and baseline
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          mkdir -p measured baseline
          gh run download "${{ github.run_id }}" -n perf -D measured
          run_id="$(gh run list --workflow agent-perf.yml --branch main \
            --status success --limit 1 --json databaseId --jq '.[0].databaseId')"
          if [ -n "$run_id" ]; then
            gh run download "$run_id" -n perf -D baseline || true
          fi
      - name: Comment and label
        if: hashFiles('measured/perf.json') != '' && hashFiles('baseline/perf.json') != ''
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          scripts/perf/perf.sh publish \
            --pr "${{ github.event.pull_request.number }}" \
            --base baseline/perf.json --current measured/perf.json \
            --bloat measured/bloat.txt

  trend:
    if: >-
      github.event_name == 'schedule' ||
      (github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main')
    needs: measure
    runs-on: ubuntu-latest
    permissions:
      actions: read
      contents: write
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          persist-credentials: false
          ref: ${{ github.event.repository.default_branch }}
      - name: Download measurements
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: gh run download "${{ github.run_id }}" -n perf -D .
      - name: Trend input
        run: scripts/perf/perf.sh trend --input perf.json --output benchmark.json
      - name: Update gh-pages trend
        uses: benchmark-action/github-action-benchmark@4322e5726e6334590d251fc4f92bec0efafc45dc # v1
        with:
          tool: customSmallerIsBetter
          output-file-path: benchmark.json
          github-token: ${{ secrets.GITHUB_TOKEN }}
          auto-push: true
          gh-pages-branch: gh-pages
          benchmark-data-dir-path: perf
```

The `measure` job runs PR-controlled code with a read-only token and persisted
checkout credentials disabled, and it restores the trusted `scripts/perf/`
helper from the pull request base SHA before measuring. Write-scoped comment,
label, and `gh-pages` work runs in the separate `publish` and `trend` jobs, so a
same-repo PR never executes its own helper with a write token. The `publish` job
is skipped for fork PRs, whose `GITHUB_TOKEN` is read-only, and it checks out the
base SHA so it runs the trusted helper. Fork comments are posted later by
`agent-perf-comment`, which also checks out only the default branch. The hard
gate runs inside `measure` before upload, so a fork PR still fails on a >20%
regression. `publish` uses `!cancelled()`, so a failed hard gate still posts
the comment and label before the job reports the helper status. Nightly `main` refreshes the baseline artifact and
the `gh-pages` trend page; the `trend` job only runs for scheduled or
`main`-dispatched workflows and checks out the default branch, so
branch-controlled code never receives the write token. The base lookup is
best-effort: when no baseline is present the comment step is skipped, and the
next successful `main` run provides the baseline.

## Idle repaint and CPU measurement

The `--help` startup smoke above does not exercise a live window or its repaint
scheduler. `scripts/perf/idle.sh` launches the real GUI in an isolated temporary
`HOME` (re-executing under `xvfb-run -a` when no display is set), waits for
startup to settle, and samples the process for a fixed window:

```bash
# Build release and measure 10 s after a 2 s warmup.
scripts/perf/idle.sh measure --output idle.json

# Measure an existing binary or take a shorter sample.
scripts/perf/idle.sh measure --binary target/release/repterm --skip-build \
  --warmup 2 --seconds 10 --output idle-after.json
```

Each JSON file records `cpu_percent` from `/proc/<pid>/stat`, `frame_hz` and
`frames` from the optional `REPTERM_FRAME_TRACE` timestamp stream (inactive
unless the measurement sets it), plus `sample_seconds`, `warmup_seconds`,
`commit`, `ref`, `timestamp`, `platform` and `binary`. Save one file before a
change and one after it to compare idle CPU and frame cadence; artifacts such
as `idle.json` are git-ignored.

### Repaint schedule before and after

The UI now schedules periodic work only when it can affect the visible window:

| Source | Before | After |
| --- | --- | --- |
| Terminal cursor blink | Every pane requested a repaint every 250 ms even when unfocused or behind another modal | Only the focused pane's visible window schedules a frame, and it sleeps until the next blink phase |
| Git status probe | Spawned a probe and requested a repaint every 2 s regardless of focus or visibility | Polls only while the window is focused and visible, schedules the remaining interval instead of resetting it, and lets an in-flight probe wake the UI when done |
| Footer clock/CPU/RAM | Requested a 1 s repaint even while hidden or unfocused | Polls only while the window is focused and visible; the clock and samples still refresh on focus |
| System and ports panels | Refreshed every 3 s whenever open | Refresh only while the window is focused and visible |
| Chat streaming | `poll_chat` requested an immediate repaint every frame while the receiver existed, including while waiting for the first token | The LLM worker wakes the UI once per received batch; `poll_chat` no longer polls continuously |

A spot check in a headless egui app-loop harness (no working wgpu surface)
reproduced the idle effect over a multi-second sample:

| Scenario | Before | After |
| --- | --- | --- |
| Window unfocused or occluded | ~4 frames/s, 0.3-0.7% process CPU | no steady frames after startup, 0.0% CPU |
| Window focused with cursor blink | ~4 frames/s, 0.3-0.7% CPU | ~4 frames/s, 0.3% CPU |

Capture the same `cpu_percent` and `frame_hz` fields with `scripts/perf/idle.sh`
on a desktop session where the real window and GPU renderer are available.

Event-driven updates remain immediate: PTY output (`Wakeup`), notification
clicks, search results, background branch/diff probes and local user input
still call `request_repaint()`. Streaming chat wakes on each network batch, and
long-running command updates keep their 100 ms/250 ms/1 s polling cadence.
Session autosave keeps its 10 s timer when `remember_session` is enabled so
crash snapshots still advance in the background.

### Limitations

- A live-window sample needs a display and a working wgpu backend. On headless
  runners without EGL/Vulkan surface support, `scripts/perf/idle.sh` cannot
  record numbers even though the helper's unit test uses a stub process.
- A focused window with `cursor_blink` enabled still renders at the cursor
  blink cadence (about 4 frames/s), and the footer clock adds a 1 s timer plus
  the 2 s focused Git probe. Those are visible animations/status updates, not
  idle background work.
- The measurement is advisory and records one scenario (`idle`). It does not
  add a CI threshold yet; compare saved JSON files on the same machine instead.
- `REPTERM_FRAME_TRACE` writes one line per frame and should only be enabled
  for measurement runs.

## Regression triage

When the label appears, start with the largest crate and the largest symbol,
then confirm the dependency or vendor change:

```bash
cargo bloat --release --crates -n 20
cargo bloat --release -n 5
cargo tree -i <new-or-large-crate>
git diff --stat Cargo.toml Cargo.lock vendor/
du -sh vendor/*
```

The read-only agent prompt in
[`scripts/perf/perf-prompt.md`](../scripts/perf/perf-prompt.md) asks for the
likely culprit, evidence, the top five symbols, and one next step. Keep the
agent read-only: it must not edit files, push, use `gh`, or install packages.
`perf.sh bloat --input bloat.txt` renders the same top-five section for the PR
comment without an agent.

## Assumptions

- `startup_ms` is only the process smoke from the issue (`timeout 10s ./repterm
  --help`); it does not cover egui first-frame startup. Add the harness before
  documenting first-frame coverage.
- `memory_kb` and `frame_ms` are optional because sampling `/proc/self` and
  driving a 10k-line scrollback need a GUI harness. Missing values do not fail
  a comparison.
- Budgets are Linux targets. Other platforms can still record `perf.json` and
  compare deltas without enforcing the Linux absolute numbers.
