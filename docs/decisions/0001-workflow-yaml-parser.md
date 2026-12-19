# 0001: Workflow YAML parser

- Status: Accepted
- Date: 2026-12-16
- Issue: #158

## Context

`src/workflows.rs` parses workflow files with an in-tree, indentation-based
YAML subset parser so repterm keeps a small dependency and binary footprint.
The supported workflow format only needs mappings, sequences, quoted/plain
scalars, comments and small one-line flow collections. The parser is now
covered by property and deterministic fuzz tests alongside the workflow
fixtures and malformed-input tests.

We evaluated replacing the parser with a maintained serde-compatible YAML
crate. Candidates checked against crates.io metadata and a small release build:

| Option | Version | License | Maintenance | Added normal dependencies / size | Subset fit |
| --- | --- | --- | --- | --- | --- |
| Retain in-tree parser | current | MIT (project) | Owned in repo, ~330 parser lines | None; 0 bytes binary growth, 0 s build growth | Exact subset; retains YAML 1.1 `yes`/`no`/`on`/`off` booleans and existing error wording |
| `serde_norway` | 0.9.42 | MIT OR Apache-2.0 | Fork of deprecated `serde_yaml`; last crates.io release 2024-12-21 | 68.9 KB crate, ~8.7k LoC, 7 extra packages including `unsafe-libyaml-norway` | serde-compatible, broader YAML; adds unsafe parser and dependency surface |
| `serde_yaml_ng` | 0.10.0 | MIT | Fork of `serde_yaml`; last crates.io release 2024-05-26 | 63.8 KB crate, ~8.7k LoC, `unsafe-libyaml` plus 4 direct dependencies | Same tradeoff; no release activity for over two years |
| `serde-saphyr` | 3.1.0 | MIT OR Apache-2.0 | Actively maintained; release 2026-12-13 | 860 KB crate, ~33.6k LoC; 15 extra packages even with only the `deserialize` feature | serde-compatible and panic-free focus, but much heavier than the required subset |
| `serde_yaml` / `serde_yml` | 0.9.34+deprecated / 0.0.13 | MIT OR Apache-2.0 | Both explicitly deprecated/unmaintained | `serde_yaml` pulls `unsafe-libyaml`; `serde_yml` is a shim to `noyalib` | Rejected on maintenance grounds |

The build numbers above come from a minimal release binary in a temporary
crate using the pinned toolchain, with cached crates and a clean target
directory. The baseline (`serde` + `serde_json`) built in 4.9 s at 551,416
bytes. `serde_norway` built in 7.5 s at 737,968 bytes (+186,552 bytes, +34%,
+2.6 s). `serde-saphyr` with only `deserialize` built in 14.2 s at 1,901,056
bytes (+1,349,640 bytes, +245%, +9.3 s). Unique normal packages rose from 14 to
21 and 29 respectively. These are small-consumer measurements, not a full
repterm release build, so the actual delta for repterm would be at least this
order. Retaining the parser has zero delta for both the binary-size and
build-time performance gates.

## Decision

Retain the in-tree parser and harden it instead of adding a YAML crate:

- Document the exact supported YAML subset and intentional limitations in
  `docs/WORKFLOWS.md`.
- Enforce explicit limits: 256 KiB file size, 4,096 YAML lines, and 32 levels
  of block or flow nesting.
- Reject malformed quotes, unclosed or mismatched flow brackets, empty flow
  items, and malformed flow mappings with actionable errors.
- Add deterministic property/fuzz tests for workflow and pack round-trips and
  panic-free parsing, plus regression tests for malformed input and limits.

No new dependency is added, so the existing dependency policy, `cargo deny`,
`cargo audit`, binary-size and build-time gates stay unchanged.

## Consequences

Positive:

- Zero dependency, supply-chain, build-time and binary-size cost.
- Existing fixtures, JSON/YAML imports, exports, parameter handling and error
  behavior stay compatible.
- The parser's exact behavior and limits are now documented and tested.

Negative:

- The project owns the subset parser and its maintenance.
- Full YAML features (block scalars, anchors/aliases, tags, multiline scalars,
  multi-document streams) remain intentionally unsupported.

Revisit this decision if workflows need more of YAML than the documented
subset, or if parser maintenance starts competing with feature work. If that
happens, prefer an actively maintained crate such as `serde-saphyr` over the
deprecated `serde_yaml`/`serde_yml` forks, and require fixture round-trips,
malformed-input tests, `cargo deny check`, `cargo audit`, and the performance
gates before switching.
