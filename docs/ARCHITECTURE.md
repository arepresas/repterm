# Architecture

`repterm` is a flat binary crate. The terminal, tab, LLM, and tool layers stay
independent; the UI state and `eframe` integration live under `src/app/`.

## Module map

| Module | Owns | Add here when... |
| --- | --- | --- |
| `src/app/mod.rs` | `App` struct and cross-feature field ownership, shared `eframe::App` loop, panel mount order, tab add/close wiring | A new top-level panel is mounted or the frame lifecycle changes |
| `src/app/init.rs` | `App::new` construction, workspace loading, initial tab restore, instance lock setup | Startup wiring or initial state construction changes |
| `src/app/appearance.rs` | Theme/font application and terminal font/cursor mapping from settings | Appearance or terminal font/cursor settings change |
| `src/app/session.rs` | Workspace snapshots, autosave, instance locking, workspace switching, lock notice, crash recovery | Session persistence or workspace switching changes |
| `src/app/shortcuts.rs` | Pre-key prompt capture, palette shortcut gating, clipboard translation, terminal and global shortcut dispatch, `palette_available`, `ctrl_k_shortcut_allowed` | A keyboard shortcut or global key handling path changes |
| `src/app/pane_actions.rs` | Pane splitting, active-pane close, close-pane confirmation, pane prefix (`Ctrl+D` sequence) handling | Pane lifecycle actions change |
| `src/app/search_ui.rs` | Search shortcut handling, background search updates, search bar rendering | Find-in-scrollback interaction changes |
| `src/app/tab_bar.rs` | Tab bar rendering and tab title badge rows | Tab bar contents or layout change |
| `src/app/terminal_panel.rs` | Central pane layout/rendering, pane geometry, terminal link hover/open, ghost/search/block overlays | Terminal pane rendering or hover interaction changes |
| `src/app/titles.rs` | Tab/pane title parsing, cwd derivation, credential filtering, title clipping | Title formatting or saved-title filtering changes |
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
| `src/app/settings.rs` | Settings dialog/form (`SettingsForm` owns form-only state), model loading, save/cancel flow | Settings fields or validation change |
| `src/app/ssh_picker.rs` | SSH host picker, startup command, remote marker opt-in | SSH selection or connection UI changes |
| `src/app/container_panel/` | Container and Kubernetes panel state, tabs, confirmations, and command-tab opening | Container/kubectl workflow changes |

Supporting modules outside `src/app/` keep their existing responsibilities:

- `src/tabs.rs` owns the PTY tab collection, terminal backends, command-block
  capture, and task state.
- `src/tabs/markers.rs` owns OSC event-file creation, marker reads/truncation,
  and exec-wrapper marker filtering; `src/tabs/tests.rs` holds its tests.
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
- `src/ssh.rs` owns `~/.ssh/config` parsing, SSH argument construction and the
  opt-in remote marker protocol carried over the encrypted SSH PTY.
- `src/test_results.rs` owns local test-result parsing, structured summaries, and
  quoted targeted rerun command generation for command blocks.
- `src/containers.rs` owns Docker/Podman/kubectl detection, output parsing, target validation, and command construction for the container panel.

Types moved out of the old `app.rs` are re-exported from `src/app/mod.rs`, so
`crate::app::{ChatState, PermissionDecision, PermissionRequest, ToolTurn}` keeps
working.

## Module size exceptions

New and extracted modules under `src/app/` stay comfortably below the roughly
500-line guideline. The following pre-existing pure feature/rendering modules
remain above it and are documented exceptions; split them in a separate
behavior-preserving change when touching them heavily:

- `src/app/block_ui.rs`, `src/app/chat.rs`, `src/app/chat_ui.rs`,
  `src/app/exec_run.rs`, `src/app/git_panel.rs`, `src/app/history_palette.rs`,
  `src/app/palette.rs`, `src/app/settings.rs`, and `src/app/system_panel.rs`
  (large feature render/control surfaces; `chat` and `git_panel` already keep
  their tests in `<module>/tests.rs`).
- `src/tabs.rs` still combines PTY lifecycle, command-block capture, and task
  state around shared `Pane`/`Tabs` state. Marker/event-file helpers and the
  test suite were extracted to `src/tabs/markers.rs` and `src/tabs/tests.rs`;
  further splitting would need to move the shared pane state first and is left
  for a follow-up behavior-preserving refactor.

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
