# Upstream work for egui_term

Goal: shrink the local patch list in `README.repterm.md` and get repterm fixes
merged into <https://github.com/kemokempo/egui_term>.

Status legend: `todo` not started, `sent` PR opened upstream, `merged` landed
upstream and can be removed from the vendored tree.

| Item | Local patch | Upstream status | Notes |
| --- | --- | --- | --- |
| Ctrl+U and Ctrl+Shift+U send `0x15` | `src/bindings.rs` | merged upstream (`91b03bc`) | Present in upstream `main`; kept until the next sync to keep this tooling change scoped, then drop. |
| Mouse capture and Shift-to-select | `src/view.rs` (`PointerRoute`, `primary_route`) | todo | Forward plain drags to applications that enable mouse reporting, keep Shift for text selection, and keep the route stable for the whole drag. Add unit tests from `pointer_route_tests`. |
| Selection copy confirmation | `src/view.rs` (`finish_selection`, `OutputCommand::TextSelectionSettled`) | todo | Upstream only copies to the clipboard. Emitting an egui output command lets hosts show feedback without polling. |
| egui/alacritty version bump | `Cargo.toml` | merged upstream (`31bbc7a` tracks newer versions) | Re-evaluate on sync; upstream now depends on `alacritty_terminal 0.26` and newer egui. |
| Prompt-preserving output injection | `src/backend/mod.rs` | todo (design discussion first) | Useful for any host that writes status output while a prompt is open, but it reaches into `alacritty_terminal` internals. Propose `TerminalBackend::inject_output` plus the prompt restore helper, with tests. |
| Agent `!` draft overlay and prompt indicator | `src/view.rs` | repterm-specific (do not upstream) | Tied to repterm's chat feature and prompt symbols. Keep local unless the widget grows a general overlay API. |

## Process

1. Open one small PR per item, starting with mouse capture and the Ctrl+U
   cleanup (if it is still needed after the next sync).
2. Link the PR here and change the status to `sent`.
3. When a fix is released, sync `vendor/egui_term`, remove the corresponding
   patch row from `README.repterm.md`, and delete the code only if the merged
   upstream version is equivalent.

At least one upstream PR is required before issue #66 can be closed. No
upstream PR has been opened yet: creating one needs network write access to
`Harzu/egui_term`, which is outside this repository's automation. Issue #66
stays open until a PR is linked here.
