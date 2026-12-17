# 0002: Terminal image protocol support

- Status: Accepted
- Date: 2026-12-16
- Issue: #175

## Context

repterm uses the vendored `egui_term` widget on top of `alacritty_terminal 0.26`.
Terminal applications can emit images with the Kitty graphics protocol (APC
`ESC _ G ... ST`) or Sixel (DCS). `alacritty_terminal`'s VTE handler does not
implement either protocol, so text parsing already ignores those sequences, but
the widget never advertises support and cannot display an image.

The feature must be opt-in, must not alter text layout or selection, and must
treat all terminal output as untrusted. A single protocol should be implemented
end to end first so decoder and maintenance scope stay bounded.

## Decision

Implement the **Kitty graphics protocol** rather than Sixel:

- Kitty uses self-contained APC commands with explicit image ids, placement
  metadata, chunking and a capability query/reply. Its direct payload formats
  include PNG and raw RGBA/RGB, which fit repterm's `egui` texture model and the
  already locked `png`/`flate2` crates. Sixel is a DCS format with palette and
  raster decoding that would require a separate decoder and more parser state.
- Both APC and DCS are currently ignored by `alacritty_terminal 0.26`. Kitty's
  APC payload is ignored by VTE without invoking the handler, so the filter
  must act on the raw PTY byte stream before the VTE parser.
- Support the common subset needed for representative images and plots:
  query, transmit, transmit-and-display, place, delete, direct base64 payloads,
  PNG/RGBA/RGB formats, zlib compression for raw formats, chunked transmission,
  image/placement ids, cell sizing, sub-cell pixel offsets (`X`/`Y`) and
  z-order. Respect `C=1` cursor suppression; otherwise advance the cursor past
  the image.

### Backend and vendor changes

Repterm keeps the changes in `vendor/egui_term` and records them in the patch
table in `vendor/egui_term/README.repterm.md`:

- `src/image.rs` contains the incremental APC filter, Kitty control parser,
  base64/PNG/zlib decoders, bounded in-memory image store and placement
  metadata. The store is capped at 32 stored images, 128 placements, 32 MiB of
  decoded pixels per pane, 2,500,000 pixels per image (2,048 pixels per
  dimension) and 16 MiB of buffered base64 data per transmission.
- `src/pty_loop.rs` replaces the widget's use of alacritty's event loop with a
  local loop that keeps the same write, resize, child-exit and synchronized
  update behavior while filtering raw PTY bytes under the terminal lock.
  Images are anchored to the grid cursor at the exact point in the byte stream
  and replies are written back to the PTY.
- `src/backend/settings.rs` adds opt-in `images_enabled` (default `false`), and
  `src/backend/mod.rs` exposes `set_images_enabled` plus image placements in
  `RenderableContent`. Disabling support clears decoded image memory.
- `src/view.rs` maintains a texture cache per pane and paints images after the
  pane background but before cell backgrounds and text, so text layout,
  selection rendering and clipboard text are unchanged.
- The normalized `vendor/egui_term/Cargo.toml` adds direct `polling`, `png`,
  `flate2` and `log` dependencies; all are already present in the repository
  lockfile, so no new packages enter the graph.

### Host changes

`Settings.terminal_images` (default `false`), the Settings checkbox, the sample
settings file and `Tabs::set_terminal_images` propagate the opt-in to existing
and new panes. The README documents the setting, supported subset, limits and
compatibility notes.

## Security and resource bounds

- Support is off by default; when off, Kitty commands are not decoded and
  queries are not answered, so applications do not advertise/use images.
- Only direct base64 transmission (`t=d`) is accepted. File paths, temporary
  files and shared memory (`t=f`, `t=t`, `t=s`) are rejected so terminal output
  cannot make repterm read local files.
- Dimension validation runs before allocation. Pixel bytes, encoded chunks,
  pending transmissions, stored images, placements and APC payloads are all
  bounded. Malformed base64, PNG, control data, unknown ids and unsupported
  actions/formats are rejected with short bounded error replies; payload bytes
  are never echoed or logged.
- Decoded images are memory-only per pane, are cleared when support is turned
  off, and are not persisted in settings, workspaces or sessions. They do not
  modify the terminal grid or selection and are not sent to the AI context.

## Compatibility and limitations

- Supported: Kitty query/transmit/display/place/delete, direct PNG/RGBA/RGB,
  raw zlib compression, chunking, ids/placements, sizing, sub-cell offsets and
  z-order, cursor advancement (with `C=1` opt-out).
- Unsupported and rejected: Sixel, Kitty animations/frames, source cropping
  (`x`/`y`), file/temp/shared memory transfers, compressed PNG, and arbitrary
  compressed payload formats.
- Images scroll with their anchored grid line and are clipped to the pane.
  Applications that position images outside the visible grid or rely on Kitty
  animation frames need a future extension.
- Tests live in `vendor/egui_term/src/image.rs` and `tests/terminal_images.rs`;
  vendor changes are covered by the patch inventory and
  `scripts/check-vendor-sync.sh`.

## Consequences

Positive:

- Repterm can display PNG and raw Kitty images and plots without a new
  protocol dependency or unsafe file access.
- The opt-in, resource caps and rejection paths are testable headlessly and do
  not regress existing terminal behavior when disabled.

Negative:

- Repterm now maintains a small local PTY event loop and image decoder in the
  vendored widget; upstream syncs need to preserve that patch.
- Sixel-only applications and Kitty animation/file transfers are not supported
  until a follow-up extends the subset.
