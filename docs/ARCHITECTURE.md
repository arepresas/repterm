# Architecture

`repterm` is a flat binary crate. The terminal, tab, LLM, and tool layers stay
independent; the UI state and `eframe` integration live under `src/app/`.

## Module map

| Module | Owns | Add here when... |
| --- | --- | --- |
| `src/app/mod.rs` | `App` struct, construction, shared colors, `eframe::App` loop, tab add/close wiring | A new top-level panel is mounted or the frame lifecycle changes |
| `src/app/block_ui.rs` | Command-block gutter, hover toolbar, copy/re-run/explain/bookmark actions | Command-block rendering or actions change |
| `src/app/chat.rs` | `ChatState`, sending, streaming, cancellation, retry, inline agent answers, tool-turn execution loop and `Settings::max_tool_rounds()` | The chat request/response lifecycle or tool-round loop changes |
| `src/app/exec_run.rs` | Approved `exec` runs in the tab PTY, marker extraction, cancellation timeout | PTY command execution or `<exec-output>` capture changes |
| `src/app/chat_ui.rs` | Chat panel, permission modal, copy toast, chat bubbles | The look or layout of chat, permissions, or copy feedback changes |
| `src/app/context.rs` | Terminal lines, selection, and context sent to the model | The prompt context or terminal privacy filtering changes |
| `src/app/tools_turn.rs` | `ToolTurn`, `PermissionRequest`, `PermissionDecision`, permission policy, `consume_once` | Tool approval or one-shot permission handling changes |
| `src/app/git_panel.rs` | Branch picker, changes panel, diff cache (`DiffKey`, `MAX_DIFF_LINES`), repo polling | Git status, branch switching, or diff rendering changes |
| `src/app/footer.rs` | Session footer labels and the CPU/RAM/clock sampling hook | Footer contents or layout change |
| `src/app/keymap.rs` | Shortcuts, clipboard translation, PTY `events::Action` dispatch | A keyboard shortcut or PTY event response is added |
| `src/app/palette.rs` | Command palette for workspaces, tabs, git, AI and settings | Palette selection changes workspace, tab, branch or app state |
| `src/app/settings.rs` | Settings dialog/form, model loading, save/cancel flow | Settings fields or validation change |

Supporting modules outside `src/app/` keep their existing responsibilities:

- `src/tabs.rs` owns the PTY tab collection, terminal backends, and command-block capture.
- `src/blocks.rs` owns the bounded command-block model, bookmark restoration, prompt fallback, and AI failure prompts.
- `src/llm.rs` owns request building, streaming, and provider transport.
- `src/exec.rs` owns the opt-in agent command policy, risk levels, session key,
  PTY markers, and audit log.
- `src/tools.rs` owns tool definitions, path policy, and execution.
- `src/gitinfo.rs` owns git probes, branch/diff commands, and repository types.
- `src/chat_view.rs` owns markdown/code-block rendering helpers.
- `src/persistence.rs` owns session snapshots, workspaces, secret filtering and crash detection.
- `src/session.rs` owns CPU/RAM/clock sampling.
- `src/settings.rs` owns settings persistence.

Types moved out of the old `app.rs` are re-exported from `src/app/mod.rs`, so
`crate::app::{ChatState, PermissionDecision, PermissionRequest, ToolTurn}` keeps
working.

## Adding UI

1. Put new state next to the feature that owns it, not in `App` unless the frame
   loop or another feature genuinely needs it. `App` fields are visible to the
   child modules under `src/app/`.
2. Add a new `impl App` method in the owning module. Use `pub(super)` only when
   the parent module or a sibling module calls it.
3. Mount a new panel from `impl eframe::App for App` in `src/app/mod.rs` so panel
   order stays explicit.
4. Add shortcuts in `src/app/keymap.rs` and keep the README **Controls** table in
   sync; do not add behavior changes as part of a file split.
5. Keep every file under `src/app/` below roughly 500 lines. Move tests for a
   large module into `src/app/<module>/tests.rs` and declare
   `#[cfg(test)] mod tests;`.

## Local checks

The repository gates are documented in `CONTRIBUTING.md`:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
```
