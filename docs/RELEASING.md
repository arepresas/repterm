# Releasing repterm

Repterm releases are driven by `release-please` from `main`. This runbook is the
human gate between the Release PR and the published `.deb`, archives, and
`SHA256SUMS`. The helper is
[`scripts/release/release-check.sh`](../scripts/release/release-check.sh); it
never merges, tags, or publishes anything.

`release-please` opens a Release PR titled
`chore(release): release X.Y.Z`. While the version is below `1.0.0`, `feat` and
breaking commits bump the minor version and `fix` bumps the patch version. Only
stable `vX.Y.Z` releases are published.

## Five-step runbook

### 1. Check the Release PR metadata

Fetch tags so the helper can resolve the previous release, then run the check
with the current PR title:

```bash
gh pr checkout <PR>
git fetch origin --tags --force
title="$(gh pr view <PR> --json title --jq .title)"
scripts/release/release-check.sh check --title "$title" --base-ref origin/main
```

The helper verifies:

- the title matches the `release-please` pattern and contains a stable semver;
- `Cargo.toml`, `.release-please-manifest.json`, and the title agree;
- the bump matches the commits since the previous release (`feat`/breaking =
  minor, `fix` = patch before `1.0.0`; breaking = major after `1.0.0`);
- `CHANGELOG.md` has the version heading and no `TODO`, `fixup!`, or `squash!`;
- commit subjects are Conventional Commits with a scope allowed by
  `commitlint.config.js`.

A failure blocks the release. The helper prints the exact mismatch and the fix.

### 2. Review the draft user-facing notes

Generate the read-only notes from the same commit range:

```bash
scripts/release/release-check.sh notes --base-ref v<previous> --version <X.Y.Z>
```

The draft has `Highlights`, `Breaking`, `Platform support`, and `Upgrade steps`
sections. The `Platform support` section repeats the Linux-first platform
policy from [README.md](../README.md#platform-support) in every release note,
including that macOS and Windows are build-only targets and which features are
Linux-only. In CI the `publish` command posts the same draft as a PR comment. A
human reviews it and copies the approved text into the GitHub Release body;
nothing is generated on the published release automatically.

### 3. Verify local gates, audit, and artifacts

Run the normal gates from [CONTRIBUTING.md](../CONTRIBUTING.md), then audit the
lockfile:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo audit
cargo deny check
```

If you built the `.deb` locally, smoke it in the same container the issue
targets; otherwise run this after step 5, when `release.yml` has produced
the artifacts. `--sums` verifies every entry in the aggregate, so a deb-only
local build needs the full `dist/` asset set or a deb-only sums file:

```bash
scripts/release/release-check.sh smoke \
  --version <X.Y.Z> \
  --binary target/release/repterm \
  --deb dist/repterm_<X.Y.Z>_amd64.deb \
  --sums dist/SHA256SUMS \
  --container
```

`smoke` checks that `repterm --version` matches `Cargo.toml`, the `.deb` control
version and `/usr/bin/repterm` payload, the aggregate `SHA256SUMS`, and an SBOM. With
`--container` it installs the `.deb` in `ubuntu:24.04` and runs
`repterm --help`. Generate a local SBOM and signature when you are inspecting
artifacts by hand:

```bash
scripts/release/sbom.sh generate --artifact dist/repterm_<X.Y.Z>_amd64.deb
scripts/release/sign.sh sign --key "$GPG_KEY_ID" --dir dist
scripts/release/sign.sh verify dist/*.asc
```

Use `--allow-missing-sbom` only while a release job has not been wired to
generate the SBOM; once the job in
[docs/SUPPLY-CHAIN.md](SUPPLY-CHAIN.md) is active, the check is a hard failure.

### 4. Merge the Release PR yourself

A human merges the Release PR (for example the GitHub **Merge pull request**
button). It is never auto-merged. Merging makes `release-please` create the tag
and GitHub Release, and `release.yml` builds and uploads the Linux, macOS, and
Windows artifacts plus `SHA256SUMS`.

### 5. Verify the published release

Confirm the GitHub Release has the expected version, the human-approved notes,
the `.deb` (with its SBOM and `.asc` signature), the platform archives, the
SBOM/signature files for each asset, and the aggregate `SHA256SUMS`. Verify the signatures
with the published key, then download the Linux `.deb` and run:

```bash
sudo apt install ./repterm_<X.Y.Z>_amd64.deb
repterm --version
```

If the version, notes, or assets disagree, stop and repair the release before
announcing it.

## When a check fails

The helper's `publish` command applies the `release:blocked` label and posts a
comment with the failure and the fix. It never merges. Common fixes:

- Run `cargo fmt --all` and the local gates, then push the formatting fix.
- Fix the commit message or scope, or squash the `fixup!` commit.
- Correct `CHANGELOG.md` entries and re-run `release-please`; do not hand-edit
  the version in the Release PR.

After the update, re-run `check` (or let the workflow re-run on the new push).
release-please opens its PR with `GITHUB_TOKEN` (see `release.yml`), so its
`pull_request` runs may wait for maintainer approval; approve the run, or use a
PAT, before relying on the automatic re-run. The label is removed only when
every check passes.

## Workflow wiring

The workflow YAML is maintainer-owned because agents cannot edit
`.github/workflows/*`. The helper ships with this document and is inert until a
maintainer adds the workflow below. Before enabling it, add `scripts/release/`
to the protected-path regex and to the restore/`git clean` lists in
`agent-todo.yml`, together with the existing `scripts/agent/`, `scripts/perf/`,
and `scripts/repro/` entries. Until then, a Release PR can replace the helper.

```yaml
name: agent-release-check

on:
  pull_request:
    types: [opened, edited, reopened, synchronize]

permissions:
  contents: read

concurrency:
  group: agent-release-check-${{ github.event.pull_request.number }}
  cancel-in-progress: true

jobs:
  check:
    if: >-
      startsWith(github.event.pull_request.title, 'chore(release):') &&
      github.event.pull_request.head.repo.full_name == github.repository
    runs-on: ubuntu-latest
    permissions:
      contents: read
      pull-requests: write
      issues: write
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          fetch-depth: 0
          persist-credentials: false
      - name: Fetch tags for the previous release
        run: git fetch origin --tags --force
      - name: Check release readiness and publish the draft
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          PR_TITLE: ${{ github.event.pull_request.title }}
          PR_BASE_REF: ${{ github.event.pull_request.base.ref }}
        run: |
          git show "origin/$PR_BASE_REF:scripts/release/release-check.sh" > /tmp/release-check.sh
          chmod +x /tmp/release-check.sh
          /tmp/release-check.sh publish --repo-root "$PWD" \
            --pr "${{ github.event.pull_request.number }}" \
            --title "$PR_TITLE" \
            --base-ref "origin/$PR_BASE_REF"
```

The helper is copied from the base branch rather than executed from the PR
checkout, so a Release PR cannot replace the gate. The job is read-only for
repository contents and only writes the PR comment and `release:blocked` label.
It runs only for same-repository Release PRs whose title matches, so fork PRs
are excluded; the helper also validates the title itself. If release-please
changes the title, the job skips, so run the step 1 check manually before
merging.

The `.deb` smoke belongs in the release workflow because the package does not
exist until after the Release PR is merged. Add it to the Linux package job in
`release.yml` after the SBOM and signing steps in
[docs/SUPPLY-CHAIN.md](SUPPLY-CHAIN.md):

```yaml
      - name: Release smoke
        if: matrix.os == 'ubuntu-22.04'
        shell: bash
        env:
          RELEASE_VERSION: ${{ needs.release-please.outputs.version }}
        run: |
          set -euo pipefail
          scripts/release/release-check.sh smoke \
            --version "$RELEASE_VERSION" \
            --binary "target/${{ matrix.target }}/release/repterm" \
            --deb "dist/repterm_${RELEASE_VERSION}_amd64.deb" \
            --sums "dist/repterm_${RELEASE_VERSION}_amd64.deb.sha256" \
            --container
```

If the SBOM is produced by a separate job, pass `--sbom PATH` instead of relying
on discovery. Keep the full `SHA256SUMS` verification in the `upload` job,
because the aggregate file is built after all platform packages are downloaded.
Keep `cargo audit` in the existing audit workflow and as a local gate in step 3.
