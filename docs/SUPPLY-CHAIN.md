# Supply-chain hardening

This page is the runbook for issue #64: dependency policy, workflow auditing,
spelling and Markdown checks, SBOMs, signed release assets, and the faster CI
layout. The release and Dependabot wiring below is now applied in
`.github/workflows/`.

The configuration, helper scripts, and workflow jobs live in the repository.
The workflow YAML stays maintainer-owned because agents cannot edit
`.github/workflows/*`; branch protection marking the new jobs required on
`main` is the remaining maintainer step, together with the release signing
secrets. Keep issue #64 open with `Refs #64` until every checklist item below
is verified.

## Local gates

Install the optional tools once, replacing each `<...-version>` placeholder with
the pinned release:

```bash
cargo install cargo-deny --version '<cargo-deny-version>' --locked
cargo install typos-cli --version '<typos-version>' --locked
cargo install zizmor --version '<zizmor-version>' --locked
npm install --global 'markdownlint-cli2@<markdownlint-version>'
scripts/ci/audit-report.sh --help
scripts/release/sbom.sh --help
scripts/release/sign.sh --help
```

Run the supply-chain gates:

```bash
cargo deny check
cargo audit
# Blocking gate (errors/high today: zero). Full-severity report is the
# informational step in the zizmor job; run it locally without the filter to
# see every remaining medium/low finding.
zizmor --persona=auditor --min-severity=high .github/workflows
typos
markdownlint-cli2 "**/*.md"
```

`deny.toml` covers advisories, licenses, bans, and sources. Direct dependencies
are MIT/Apache-2.0; the allow list also includes the permissive licenses already
present in the transitive graph (Unicode tables, fonts, and small utility
crates). Copyleft-only terms stay denied, and a new exception must name one
crate instead of widening the list. The four ignored RUSTSEC entries mirror
`.cargo/audit.toml`: they are unmaintained crates with no patched release, so
remove an entry when its parent dependency upgrades.

| File | Purpose |
| --- | --- |
| `deny.toml` | `cargo deny check advisories licenses bans sources` |
| `codeql-config.yml` | CodeQL Rust `security-and-quality` configuration |
| `zizmor.yml` | Workflow audit configuration (no global disables) |
| `typos.toml` | Spell-check exclusions for generated/vendored files |
| `.markdownlint-cli2.jsonc` | Markdown lint rules |
| `scripts/ci/audit-report.sh` | Render RUSTSEC ID, crate, CVSS, and fix command |
| `scripts/release/sbom.sh` | CycloneDX SBOM per release asset |
| `scripts/release/sign.sh` | Detached GPG `.asc` signing and verification |

## Required jobs

These jobs live in `ci.yml`; mark them required on `main` together with the
existing checks after this PR is green:

- `deny`
- `codeql`
- `zizmor`
- `typos`
- `markdownlint`

Keep `fmt` and `clippy` Linux-only for speed. Run `build` on Linux, macOS, and
Windows. `test` stays on Linux unless a platform-specific failure is found.
Pin every new action by commit SHA before merging a snippet; the tags above are
shown only for readability.

### deny

```yaml
  deny:
    name: deny
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
      - uses: dtolnay/rust-toolchain@39008827e6b4319a349e9a42dfc90579dd25f1ca # stable
        with:
          toolchain: 1.99.1
      - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2
      - run: cargo install cargo-deny --version '<cargo-deny-version>' --locked
      - run: cargo deny check
```

### CodeQL

`codeql-config.yml` selects `security-and-quality` for Rust and skips generated,
vendored, and test paths. Pin every `github/codeql-action` use by SHA before
merging the workflow, and keep `init` and `analyze` on the same release:
`analyze` fails when the versions differ. Dependabot can bump one action at a
time, so a major `analyze` bump needs a maintainer to pin `init` at the same
SHA in the same change. Group `github/codeql-action*` in
`.github/dependabot.yml` so future updates land together. Agents cannot edit
`.github/workflows/*`; treat a skewed `init`/`analyze` pair as a merge blocker.

Target wiring, with both actions pinned to the same release:

```yaml
  codeql:
    name: codeql
    runs-on: ubuntu-latest
    permissions:
      contents: read
      actions: read
      security-events: write
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
      - uses: github/codeql-action/init@<pinned-sha> # v4
        with:
          languages: rust
          build-mode: none
          config-file: ./codeql-config.yml
      - uses: github/codeql-action/analyze@<pinned-sha> # v4
```

### zizmor, typos, and markdownlint

```yaml
  zizmor:
    name: zizmor
    runs-on: ubuntu-latest
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
      - uses: ./.github/actions/setup
      - run: cargo install zizmor --version '<zizmor-version>' --locked
      - run: zizmor --persona=auditor --min-severity=high .github/workflows
      - name: Full zizmor report (informational)
        continue-on-error: true
        run: zizmor --persona=auditor .github/workflows | tee zizmor-full.txt || true

  typos:
    name: typos
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
      - run: cargo install typos-cli --version '<typos-version>' --locked
      - run: typos

  markdownlint:
    name: markdownlint
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
      - run: npm install --global 'markdownlint-cli2@<markdownlint-version>'
      - run: markdownlint-cli2 "**/*.md"
```

Fix a zizmor finding at the workflow line, or ignore it there with
`# zizmor: ignore[<rule>] -- <rationale>`. Do not disable an audit globally.
The blocking gate is `--min-severity=high` (currently zero errors); the full
report stays visible as an artifact and job summary until it reaches zero,
at which point the filter is dropped.

## Faster CI

Replace the four repeated checkout/toolchain/cache blocks with one composite
action. `.github/actions/setup/action.yml` is created with:

```yaml
name: setup
description: Pinned Rust toolchain and cache
inputs:
  components:
    description: Extra rustup components
    default: ""
runs:
  using: composite
  steps:
    - uses: dtolnay/rust-toolchain@39008827e6b4319a349e9a42dfc90579dd25f1ca # stable
      with:
        toolchain: 1.99.1
        components: ${{ inputs.components }}
    - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2
```

Add `actions/checkout` before the local action in each job, then use
`steps: [{ uses: ./.github/actions/setup }]`. Switch the
test job to `cargo nextest run` (keep `cargo test` as a fallback for doctests
and the shell-helper tests), and add `sccache` only if the cache hit rate pays
for its setup time. Use this build matrix:

```yaml
  build:
    name: build (${{ matrix.os }})
    strategy:
      fail-fast: false
      matrix:
        os: [ubuntu-latest, macos-latest, windows-latest]
    runs-on: ${{ matrix.os }}
```

The target is p95 below 8 minutes with `fmt`/`clippy` on Linux only and
`build` green on all three platforms.

## SBOMs and signed assets

Generate one SBOM per release asset after packaging and before upload. The
metadata fallback works on a runner without `cargo-sbom` or `syft`; prefer
`cargo-sbom` when it is installed.

```bash
for artifact in dist/*; do
  case "$artifact" in
    *.sbom.json | *.asc | *.sha256 | */SHA256SUMS) continue ;;
  esac
  scripts/release/sbom.sh generate --artifact "$artifact"
done
```

The result is `dist/<asset>.sbom.json` next to the archive or `.deb`. Sign every
asset and SBOM with a detached GPG `.asc` signature. Keep the private key in a
repository secret, decode/import it only in the signing step, and never print
it:

```yaml
      - name: Sign release assets
        env:
          RELEASE_GPG_PRIVATE_KEY: ${{ secrets.RELEASE_GPG_PRIVATE_KEY }}
          RELEASE_GPG_KEY_ID: ${{ secrets.RELEASE_GPG_KEY_ID }}
          RELEASE_GPG_PASSPHRASE: ${{ secrets.RELEASE_GPG_PASSPHRASE }}
        run: |
          set -euo pipefail
          printf '%s' "$RELEASE_GPG_PRIVATE_KEY" | base64 --decode \
            | gpg --batch --import
          GPG_PASSPHRASE="$RELEASE_GPG_PASSPHRASE" \
            scripts/release/sign.sh sign --key "$RELEASE_GPG_KEY_ID" --dir dist
```

Signing is optional. When `RELEASE_GPG_PRIVATE_KEY` or `RELEASE_GPG_KEY_ID` is
absent, the package job warns and skips `.asc` files; verification then skips
too. Set every secret below before enabling it:

- `RELEASE_GPG_PRIVATE_KEY`: base64-encoded private key, decoded with
  `base64 --decode` before import.
- `RELEASE_GPG_KEY_ID`: key id or fingerprint used for `--local-user`.
- `RELEASE_GPG_PUBLIC_KEY`: armored ASCII public key, imported as-is. It is
  required whenever `.asc` files exist: signing succeeds without it, but the
  upload job fails before publishing.
- `RELEASE_GPG_PASSPHRASE`: optional private-key passphrase.

The `upload` job checks out the release commit with `persist-credentials: false`
before downloading artifacts, so `scripts/release/sign.sh` is available. It
imports the public key, verifies every `.asc`, and fails if any published file
lacks a signature:

```yaml
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
        with:
          ref: ${{ needs.release-please.outputs.sha }}
          persist-credentials: false
      - name: Import release public key
        env:
          RELEASE_GPG_PUBLIC_KEY: ${{ secrets.RELEASE_GPG_PUBLIC_KEY }}
        run: printf '%s' "$RELEASE_GPG_PUBLIC_KEY" | gpg --batch --import
      - run: scripts/release/sign.sh verify dist/*.asc
```

The release smoke in `scripts/release/release-check.sh` already requires an
SBOM. The `Build SHA256SUMS` step removes the per-asset `.sha256` files (and
their `.asc` signatures), then rebuilds the aggregate after the SBOM and `.asc`
files are in `dist/`, excluding only `SHA256SUMS` and emitting bare basenames:

```bash
(cd dist && find . -maxdepth 1 -type f ! -name 'SHA256SUMS' -printf '%f\0' \
  | sort -z | xargs -0 sha256sum > SHA256SUMS)
```

The upload job signs `SHA256SUMS` when the GPG secrets are configured, so the
aggregate is verifiable with the same key. Then let `gh release upload` publish
the whole directory. Cosign is an alternative to GPG: run
`scripts/release/sign.sh sign --cosign --dir dist` with `id-token: write` and
publish the resulting `*.sigstore.json` bundles.

## Audit issue enrichment

The audit job should populate the issue instead of opening a blank report. Run
`cargo audit --json`, capture failures, and render the helper output into the
issue body:

```yaml
      - name: Audit JSON
        id: audit
        run: |
          set +e
          cargo install cargo-audit --version '<cargo-audit-version>' --locked
          cargo audit --json > audit.json
          echo "failed=$?" >> "$GITHUB_OUTPUT"
      - name: Render report
        if: steps.audit.outputs.failed != '0'
        run: scripts/ci/audit-report.sh render --input audit.json --output body.md
```

The report includes each RUSTSEC identifier, affected crate and installed
version, CVSS vector or severity, patched range, and a ready-to-run
`cargo update -p <crate>` command. Reuse the existing open `security` issue
title search so repeated weeks add a comment instead of opening duplicates.
When no patched release exists, the issue stays open with the
`cargo tree -i <crate>` reverse-dependency path; add a tested lockfile fix
to the security issue before closing it.

## Dependabot patch auto-merge

Dependabot groups minor updates only; patch updates stay ungrouped so
`fetch-metadata` reports a per-PR `update-type` (it is empty for grouped PRs).
The auto-merge workflow uses GitHub's native auto-merge so a patch update
merges only after the required checks pass:

```yaml
name: dependabot-automerge
on:
  pull_request_target: # zizmor: ignore[dangerous-triggers] -- no PR code is checked out
permissions: {}
jobs:
  auto-merge:
    if: >-
      github.event.pull_request.user.login == 'dependabot[bot]' &&
      github.repository == 'arepresas/repterm'
    runs-on: ubuntu-latest
    permissions:
      contents: write
      pull-requests: write
    steps:
      - uses: dependabot/fetch-metadata@<pinned-sha> # v2
        id: metadata
      - if: >-
          steps.metadata.outputs.update-type == 'version-update:semver-patch'
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          PR_URL: ${{ github.event.pull_request.html_url }}
        run: gh pr merge --auto --squash "$PR_URL"
```

Only patch updates qualify after the split. Minor and major updates still need a
human, and branch protection remains the final gate. Auto-merge enabled with
`GITHUB_TOKEN` suffers the same limitation as any `GITHUB_TOKEN` merge: GitHub
does not start `push` workflows for that actor, so the auto-merged commit does
not trigger `release.yml` or release-please until the next push. If the release
must run immediately, put a GitHub App or PAT token in `GH_TOKEN`, or dispatch
the release workflow after the merge. Repository auto-merge must also be enabled
in the repository settings.

## Checklist

- [ ] `deny`, `codeql`, `zizmor`, `typos`, and `markdownlint` are required on
      `main`.
- [ ] Release assets include `*.sbom.json` and `.asc` signatures.
- [ ] The upload job verifies signatures and publishes a checksum that covers
      the SBOM files.
- [ ] `build` runs on Linux, macOS, and Windows; CI p95 is below 8 minutes.
- [ ] Audit issues contain the RUSTSEC ID, crate, CVSS, and fix command.
- [ ] Dependabot patch updates auto-merge only after the required checks pass.
