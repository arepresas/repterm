//! Opt-in Kitty graphics protocol support.
//!
//! repterm advertises image support only when the host explicitly enables it.
//! The protocol stream is filtered out of the PTY byte stream before the VTE
//! parser sees it, so text layout, selection and input handling stay untouched.
//! All limits are enforced while parsing and decoding untrusted output.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::Grid;
use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

/// Hard cap on an individual image dimension.
pub const MAX_IMAGE_DIMENSION: u32 = 2048;
/// Hard cap on decoded pixels per image (~10 MiB of RGBA data).
pub const MAX_IMAGE_PIXELS: usize = 2_500_000;
/// Maximum RGBA bytes for one image.
pub const MAX_IMAGE_PIXEL_BYTES: usize = MAX_IMAGE_PIXELS * 4;
/// Maximum base64 characters buffered for one transmission.
pub const MAX_ENCODED_BYTES: usize = 16 * 1024 * 1024;
/// Maximum bytes kept for all decoded images in one pane.
pub const MAX_STORE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum number of decoded images stored per pane.
pub const MAX_IMAGES: usize = 32;
/// Maximum number of placements stored per pane.
pub const MAX_PLACEMENTS: usize = 128;
/// Maximum control-data length on an APC command.
pub const MAX_CONTROL_BYTES: usize = 4096;
/// Maximum display size of one placement, in terminal cells per axis.
pub const MAX_DISPLAY_CELLS: u32 = 1024;
/// Maximum APC payload buffered before rejecting the sequence.
const MAX_APC_BYTES: usize = MAX_ENCODED_BYTES + MAX_CONTROL_BYTES + 64;

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Tightly packed, non-premultiplied RGBA pixels.
    pub pixels: Arc<[u8]>,
}

#[derive(Debug, Clone)]
pub struct RenderableImage {
    pub image_id: u32,
    pub placement_id: u32,
    pub generation: u64,
    pub image: DecodedImage,
    /// Grid line relative to the active screen; add the display offset to draw.
    pub line: i32,
    pub column: i32,
    pub columns: u32,
    pub rows: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub z_index: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageAnchor {
    /// Screen row plus the monotonic scroll offset at placement time.
    pub line: i32,
    pub column: usize,
}

struct StoredImage {
    data: Arc<DecodedImage>,
    generation: u64,
    last_used: u64,
}

struct Placement {
    anchor_line: i32,
    anchor_column: i32,
    columns: Option<u32>,
    rows: Option<u32>,
    offset_x: i32,
    offset_y: i32,
    z_index: i32,
    order: u64,
}

#[derive(Default)]
struct ScrollTracker {
    history: usize,
    rows: Vec<u64>,
    offset: i64,
}

#[derive(Default)]
pub struct ImageStore {
    images: HashMap<u32, StoredImage>,
    placements: HashMap<(u32, u32), Placement>,
    total_bytes: usize,
    next_id: u32,
    generation: u64,
    next_order: u64,
    scroll: ScrollTracker,
}

impl ImageStore {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    pub fn clear(&mut self) {
        self.images.clear();
        self.placements.clear();
        self.total_bytes = 0;
    }

    fn clear_placements(&mut self) -> bool {
        let changed = !self.placements.is_empty();
        self.placements.clear();
        changed
    }

    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    pub fn placement_count(&self) -> usize {
        self.placements.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    fn image_dimensions(&self, image_id: u32) -> Option<(u32, u32)> {
        self.images
            .get(&image_id)
            .map(|stored| (stored.data.width, stored.data.height))
    }

    fn insert_image(
        &mut self,
        id: Option<u32>,
        data: DecodedImage,
    ) -> Result<u32, &'static str> {
        let image_id = match id.filter(|id| *id != 0) {
            Some(id) => id,
            None => self.next_id.max(1),
        };
        if image_id >= self.next_id {
            self.next_id = image_id.saturating_add(1).max(1);
        }
        let bytes = data.pixels.len();
        if bytes > MAX_IMAGE_PIXEL_BYTES {
            return Err("image exceeds byte limit");
        }
        if self.images.contains_key(&image_id) {
            self.delete_image(image_id);
        }
        // Capacity limits evict the least recently used entries instead of
        // rejecting new images forever, matching how long-lived terminals
        // recover after an application stops deleting its graphics.
        while self.images.len() >= MAX_IMAGES
            || self.total_bytes.saturating_add(bytes) > MAX_STORE_BYTES
        {
            let oldest_id = self
                .images
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(stored_id, _)| *stored_id);
            let Some(oldest_id) = oldest_id else {
                break;
            };
            self.delete_image(oldest_id);
        }
        self.generation = self.generation.wrapping_add(1).max(1);
        self.next_order = self.next_order.wrapping_add(1).max(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.images.insert(
            image_id,
            StoredImage {
                data: Arc::new(data),
                generation: self.generation,
                last_used: self.next_order,
            },
        );
        Ok(image_id)
    }

    fn next_placement_id(&self, image_id: u32) -> u32 {
        let mut placement_id = 1;
        while self.placements.contains_key(&(image_id, placement_id)) {
            placement_id += 1;
        }
        placement_id
    }

    fn place(
        &mut self,
        image_id: u32,
        placement_id: u32,
        anchor: ImageAnchor,
        control: &KittyControl,
    ) -> Result<(), &'static str> {
        if !self.images.contains_key(&image_id) {
            return Err("unknown image id");
        }
        let placement_id = if placement_id == 0 {
            self.next_placement_id(image_id)
        } else {
            placement_id
        };
        let key = (image_id, placement_id);
        if !self.placements.contains_key(&key)
            && self.placements.len() >= MAX_PLACEMENTS
        {
            let oldest_key = self
                .placements
                .iter()
                .min_by_key(|(_, placement)| placement.order)
                .map(|(stored_key, _)| *stored_key);
            if let Some(oldest_key) = oldest_key {
                self.placements.remove(&oldest_key);
            }
        }
        self.next_order = self.next_order.wrapping_add(1).max(1);
        let order = self.next_order;
        if let Some(stored) = self.images.get_mut(&image_id) {
            stored.last_used = order;
        }
        let placement = Placement {
            anchor_line: anchor.line,
            anchor_column: anchor.column as i32,
            columns: control.columns,
            rows: control.rows,
            offset_x: control.offset_x,
            offset_y: control.offset_y,
            z_index: control.z_index,
            order,
        };
        self.placements.insert(key, placement);
        Ok(())
    }

    fn delete_image(&mut self, image_id: u32) -> bool {
        let removed = self.images.remove(&image_id);
        if let Some(removed) = &removed {
            self.total_bytes =
                self.total_bytes.saturating_sub(removed.data.pixels.len());
        }
        let before = self.placements.len();
        self.placements
            .retain(|(stored_id, _), _| *stored_id != image_id);
        removed.is_some() || before != self.placements.len()
    }

    fn delete_placement(&mut self, image_id: u32, placement_id: u32) -> bool {
        self.placements.remove(&(image_id, placement_id)).is_some()
    }

    fn delete_placements_for_image(&mut self, image_id: u32) -> bool {
        let before = self.placements.len();
        self.placements
            .retain(|(stored_id, _), _| *stored_id != image_id);
        before != self.placements.len()
    }

    fn delete_placement_and_image(
        &mut self,
        image_id: u32,
        placement_id: u32,
    ) -> bool {
        if self.placements.remove(&(image_id, placement_id)).is_none() {
            return false;
        }
        if !self
            .placements
            .keys()
            .any(|(stored_id, _)| *stored_id == image_id)
        {
            if let Some(removed) = self.images.remove(&image_id) {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(removed.data.pixels.len());
            }
        }
        true
    }

    /// Observes the terminal grid and returns the monotonic number of lines it
    /// has scrolled. Unlike `history_size`, this keeps advancing after the
    /// scrollback cap is reached.
    pub(crate) fn observe_grid(&mut self, grid: &Grid<Cell>) -> i64 {
        let history = grid.history_size();
        let rows = screen_row_hashes(grid);
        let delta = scroll_delta(
            self.scroll.history,
            &self.scroll.rows,
            history,
            &rows,
        );
        self.scroll.offset = self.scroll.offset.saturating_add(delta);
        self.scroll.history = history;
        self.scroll.rows = rows;
        self.scroll.offset
    }

    /// Records a scroll known from the byte stream, such as a linefeed at the
    /// bottom row, so repeated identical rows still advance the offset.
    pub(crate) fn record_scroll(&mut self, grid: &Grid<Cell>, lines: i64) {
        self.scroll.offset = self.scroll.offset.saturating_add(lines);
        self.scroll.history = grid.history_size();
        self.scroll.rows = screen_row_hashes(grid);
    }

    /// Moves placements down when the terminal scrolls its content down. The
    /// monotonic offset only tracks upward scrolling, so adjust the anchors
    /// directly to keep images attached to the same cells.
    pub(crate) fn record_scroll_down(&mut self, grid: &Grid<Cell>, lines: i64) {
        if lines <= 0 {
            return;
        }
        let lines = lines.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        for placement in self.placements.values_mut() {
            placement.anchor_line = placement.anchor_line.saturating_add(lines);
        }
        self.scroll.history = grid.history_size();
        self.scroll.rows = screen_row_hashes(grid);
    }

    /// Builds placements for the current viewport. `scroll_offset` is the
    /// monotonic scroll count from `observe_grid`; the returned line excludes
    /// the display offset, matching the grid lines used by the renderer.
    pub fn renderables(
        &self,
        scroll_offset: i64,
        cell_width: u16,
        cell_height: u16,
    ) -> Vec<RenderableImage> {
        let cell_width = cell_width.max(1) as u32;
        let cell_height = cell_height.max(1) as u32;
        let scroll_offset =
            scroll_offset.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let mut out: Vec<RenderableImage> = self
            .placements
            .iter()
            .filter_map(|((image_id, placement_id), placement)| {
                let stored = self.images.get(image_id)?;
                let image = (*stored.data).clone();
                let (columns, rows) = display_cells(
                    image.width,
                    image.height,
                    placement.columns,
                    placement.rows,
                    cell_width,
                    cell_height,
                );
                Some(RenderableImage {
                    image_id: *image_id,
                    placement_id: *placement_id,
                    generation: stored.generation,
                    image,
                    line: placement.anchor_line.saturating_sub(scroll_offset),
                    column: placement.anchor_column,
                    columns,
                    rows,
                    offset_x: placement.offset_x,
                    offset_y: placement.offset_y,
                    z_index: placement.z_index,
                })
            })
            .collect();
        out.sort_by_key(|image| {
            (image.z_index, image.image_id, image.placement_id)
        });
        out
    }
}

/// Resolves the displayed size of a placement. When only one axis is given,
/// the other follows the source image aspect ratio like the Kitty protocol.
pub(crate) fn display_cells(
    image_width: u32,
    image_height: u32,
    columns: Option<u32>,
    rows: Option<u32>,
    cell_width: u32,
    cell_height: u32,
) -> (u32, u32) {
    let image_width = image_width.max(1);
    let image_height = image_height.max(1);
    let cell_width = cell_width.max(1) as u64;
    let cell_height = cell_height.max(1) as u64;
    let clamp_cells =
        |value: u64| value.clamp(1, MAX_DISPLAY_CELLS as u64) as u32;
    match (columns, rows) {
        (Some(columns), Some(rows)) => {
            (clamp_cells(columns as u64), clamp_cells(rows as u64))
        },
        (Some(columns), None) => {
            let columns = clamp_cells(columns as u64) as u64;
            let rows = (columns * cell_width * image_height as u64)
                .div_ceil(image_width as u64 * cell_height);
            (columns as u32, clamp_cells(rows))
        },
        (None, Some(rows)) => {
            let rows = clamp_cells(rows as u64) as u64;
            let columns = (rows * cell_height * image_width as u64)
                .div_ceil(image_height as u64 * cell_width);
            (clamp_cells(columns), rows as u32)
        },
        (None, None) => (
            clamp_cells(image_width.div_ceil(cell_width as u32) as u64),
            clamp_cells(image_height.div_ceil(cell_height as u32) as u64),
        ),
    }
}

/// Hashes the visible screen rows (line 0 through the last screen line) so a
/// capped-scrollback rotation can be detected without cloning the whole grid.
fn screen_row_hashes(grid: &Grid<Cell>) -> Vec<u64> {
    let screen = grid.screen_lines();
    let columns = grid.columns();
    (0..screen as i32)
        .map(|line| {
            let row = &grid[Line(line)];
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for column in 0..columns {
                hash ^= u64::from(row[Column(column)].c as u32);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash
        })
        .collect()
}

/// Advances the monotonic scroll offset by the number of lines the grid has
/// scrolled since the previous snapshot. Before the scrollback cap, the change
/// in `history_size` is exact. Once the cap is reached `history_size` stops
/// changing while alacritty keeps rotating rows, so recover the shift by
/// matching the live screen against the previous one.
fn scroll_delta(
    prev_history: usize,
    prev_rows: &[u64],
    history: usize,
    rows: &[u64],
) -> i64 {
    if history > prev_history {
        // Before the scrollback cap the history growth is exact; a screen
        // match can over-count when redrawn rows happen to align.
        return (history - prev_history) as i64;
    }
    if history < prev_history {
        // Clearing scrollback can shrink history even though the live
        // viewport did not scroll back up; the monotonic offset never goes
        // backwards.
        return 0;
    }
    screen_scroll_delta(prev_rows, rows) as i64
}

/// Returns how many rows the live screen shifted up between two snapshots.
/// Content moves up as new output scrolls in, so current row `i` matches
/// previous row `i + shift`. Only a shift that aligns every overlapping row is
/// accepted, which avoids treating a redrawn prompt as a scroll.
fn screen_scroll_delta(prev: &[u64], current: &[u64]) -> usize {
    let len = prev.len().min(current.len());
    if len < 2 || prev[..len] == current[..len] {
        return 0;
    }
    for shift in 1..len {
        let overlap = len - shift;
        if overlap < 2 {
            break;
        }
        // Uniform rows (for example a blank screen with one new line) make
        // every shift look aligned; they cannot prove a scroll, so leave
        // those to the linefeed tracking in the PTY loop.
        let first = current[0];
        if current[..overlap].iter().all(|hash| *hash == first) {
            continue;
        }
        if (0..overlap).all(|index| prev[index + shift] == current[index]) {
            return shift;
        }
    }
    0
}

pub enum ImageSegment<'a> {
    Text(&'a [u8]),
    Kitty(&'a [u8]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterState {
    Ground,
    Apc,
}

/// Incremental APC extractor for the Kitty graphics protocol. It passes normal
/// text through unchanged and only removes `ESC _ G ... ST` commands.
pub struct ImageFilter {
    state: FilterState,
    pending_esc: bool,
    apc: Vec<u8>,
    apc_esc: bool,
    apc_overflow: bool,
}

impl Default for ImageFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageFilter {
    pub fn new() -> Self {
        Self {
            state: FilterState::Ground,
            pending_esc: false,
            apc: Vec::new(),
            apc_esc: false,
            apc_overflow: false,
        }
    }

    pub fn reset(&mut self) {
        self.state = FilterState::Ground;
        self.pending_esc = false;
        self.apc.clear();
        self.apc_esc = false;
        self.apc_overflow = false;
    }

    pub fn feed<F: FnMut(ImageSegment<'_>)>(
        &mut self,
        input: &[u8],
        mut emit: F,
    ) {
        if input.is_empty() {
            return;
        }
        let mut rest = input;
        if self.pending_esc {
            self.pending_esc = false;
            if rest[0] == b'_' {
                self.start_apc();
                rest = &rest[1..];
            } else {
                emit(ImageSegment::Text(b"\x1b"));
            }
        }
        // Iterate over state/input transitions instead of recursing, so large
        // inputs containing many APC sequences cannot overflow the stack.
        loop {
            match self.state {
                FilterState::Ground => {
                    let mut i = 0;
                    let mut found_apc = false;
                    while i < rest.len() {
                        if rest[i] != 0x1b {
                            i += 1;
                            continue;
                        }
                        if i + 1 >= rest.len() {
                            if i > 0 {
                                emit(ImageSegment::Text(&rest[..i]));
                            }
                            self.pending_esc = true;
                            return;
                        }
                        if rest[i + 1] == b'_' {
                            if i > 0 {
                                emit(ImageSegment::Text(&rest[..i]));
                            }
                            self.start_apc();
                            rest = &rest[i + 2..];
                            found_apc = true;
                            break;
                        }
                        // Non-APC escape: leave it in the text stream and
                        // continue looking for a later ESC _ pair.
                        i += 1;
                    }
                    if !found_apc {
                        if !rest.is_empty() {
                            emit(ImageSegment::Text(rest));
                        }
                        return;
                    }
                },
                FilterState::Apc => {
                    let mut i = 0;
                    let mut closed = false;
                    while i < rest.len() {
                        let byte = rest[i];
                        if self.apc_esc {
                            self.apc_esc = false;
                            if byte == b'\\' {
                                self.finish_apc(&mut emit);
                                self.state = FilterState::Ground;
                                rest = &rest[i + 1..];
                                closed = true;
                                break;
                            }
                            if byte == 0x1b {
                                self.apc_esc = true;
                                i += 1;
                                continue;
                            }
                        }
                        match byte {
                            0x1b => {
                                self.apc_esc = true;
                                i += 1;
                            },
                            0x9c => {
                                self.finish_apc(&mut emit);
                                self.state = FilterState::Ground;
                                rest = &rest[i + 1..];
                                closed = true;
                                break;
                            },
                            0x18 | 0x1a => {
                                self.apc.clear();
                                self.apc_overflow = false;
                                self.state = FilterState::Ground;
                                rest = &rest[i + 1..];
                                closed = true;
                                break;
                            },
                            _ => {
                                if !self.apc_overflow {
                                    if self.apc.len() < MAX_APC_BYTES {
                                        self.apc.push(byte);
                                    } else {
                                        self.apc_overflow = true;
                                        self.apc.clear();
                                    }
                                }
                                i += 1;
                            },
                        }
                    }
                    if !closed {
                        return;
                    }
                },
            }
        }
    }

    fn start_apc(&mut self) {
        self.state = FilterState::Apc;
        self.apc.clear();
        self.apc_esc = false;
        self.apc_overflow = false;
    }

    fn finish_apc<F: FnMut(ImageSegment<'_>)>(&mut self, emit: &mut F) {
        if self.apc_overflow {
            self.apc.clear();
            self.apc_overflow = false;
            return;
        }
        let mut payload = std::mem::take(&mut self.apc);
        if payload.first() == Some(&b'G') {
            emit(ImageSegment::Kitty(&payload[1..]));
        }
        payload.clear();
        self.apc = payload;
    }
}

#[derive(Default)]
struct PendingTransmission {
    control: KittyControl,
    data: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(crate) struct CursorAdvance {
    pub(crate) columns: Option<u32>,
    pub(crate) rows: Option<u32>,
    pub(crate) image_width: u32,
    pub(crate) image_height: u32,
    pub(crate) cursor_control: Option<u32>,
}

pub struct ImageProtocol {
    pending: Option<PendingTransmission>,
    rejected: usize,
    cursor_advance: Option<CursorAdvance>,
}

impl Default for ImageProtocol {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageProtocol {
    pub fn new() -> Self {
        Self {
            pending: None,
            rejected: 0,
            cursor_advance: None,
        }
    }

    pub fn reset_pending(&mut self) {
        self.pending = None;
        self.cursor_advance = None;
    }

    /// Rejects a Kitty command while the alternate screen is active. The
    /// alternate screen does not own the main image store, so clients get an
    /// explicit error reply (unless quieted) instead of waiting forever.
    pub(crate) fn reject_alt_screen(
        &mut self,
        payload: &[u8],
        mut reply: impl FnMut(&[u8]),
    ) {
        let control_bytes = match payload.iter().position(|byte| *byte == b';')
        {
            Some(index) => &payload[..index],
            None => payload,
        };
        self.rejected = self.rejected.saturating_add(1);
        self.send_error(
            &mut reply,
            control_id(control_bytes),
            control_quiet(control_bytes),
            "graphics not supported on alternate screen",
        );
    }

    pub(crate) fn take_cursor_advance(&mut self) -> Option<CursorAdvance> {
        self.cursor_advance.take()
    }

    pub fn rejected_count(&self) -> usize {
        self.rejected
    }

    /// Handles one Kitty APC payload (the bytes after `ESC _ G`) and returns
    /// true when the image store changed.
    pub fn handle(
        &mut self,
        payload: &[u8],
        anchor: ImageAnchor,
        store: &mut ImageStore,
        mut reply: impl FnMut(&[u8]),
    ) -> bool {
        let (control_bytes, data_bytes) =
            match payload.iter().position(|byte| *byte == b';') {
                Some(index) => (&payload[..index], &payload[index + 1..]),
                None => (payload, &[][..]),
            };
        if control_bytes.len() > MAX_CONTROL_BYTES {
            self.reject(&mut reply, None, 2);
            return false;
        }
        let mut control = match parse_control(control_bytes) {
            Ok(control) => control,
            Err(_) => {
                self.reject(
                    &mut reply,
                    control_id(control_bytes),
                    control_quiet(control_bytes),
                );
                return false;
            },
        };
        let quiet = control.quiet;
        let reply_id = control.id;

        if control.action.is_none() && self.pending.is_some() {
            let Some(mut pending) = self.pending.take() else {
                return false;
            };
            if !append_chunk(&mut pending.data, data_bytes) {
                self.rejected = self.rejected.saturating_add(1);
                self.send_error(
                    &mut reply,
                    pending.control.id,
                    pending.control.quiet,
                    "image payload too large",
                );
                return false;
            }
            if control.more.unwrap_or(0) != 0 {
                self.pending = Some(pending);
                return false;
            }
            return self.finish_transmission(
                &pending.control,
                &pending.data,
                anchor,
                store,
                &mut reply,
            );
        }

        if control.action.is_none() {
            control.action = Some('t');
        }
        if control.action != Some('q') && self.pending.is_some() {
            self.pending = None;
        }

        match control.action {
            Some('q') => {
                match validate_query(&control, data_bytes) {
                    Ok(()) => {
                        self.send_ok(&mut reply, control.id, None, quiet);
                    },
                    Err(error) => {
                        self.rejected = self.rejected.saturating_add(1);
                        self.send_error(&mut reply, reply_id, quiet, error);
                    },
                }
                false
            },
            Some('d') => self.handle_delete(&control, store, &mut reply),
            Some('t') | Some('T') => {
                if control.more.unwrap_or(0) != 0 {
                    let mut data = Vec::new();
                    if !append_chunk(&mut data, data_bytes) {
                        self.rejected = self.rejected.saturating_add(1);
                        self.send_error(
                            &mut reply,
                            reply_id,
                            quiet,
                            "image payload too large",
                        );
                        return false;
                    }
                    self.pending = Some(PendingTransmission { control, data });
                    return false;
                }
                self.finish_transmission(
                    &control, data_bytes, anchor, store, &mut reply,
                )
            },
            Some('p') => {
                let Some(id) = control.id.filter(|id| *id != 0) else {
                    self.reject(&mut reply, reply_id, quiet);
                    return false;
                };
                let placement_id = control.placement_id.unwrap_or(0);
                match store.place(id, placement_id, anchor, &control) {
                    Ok(()) => {
                        if let Some((image_width, image_height)) =
                            store.image_dimensions(id)
                        {
                            self.cursor_advance = Some(CursorAdvance {
                                columns: control.columns,
                                rows: control.rows,
                                image_width,
                                image_height,
                                cursor_control: control.cursor_movement,
                            });
                        }
                        self.send_ok(
                            &mut reply,
                            Some(id),
                            control.placement_id,
                            quiet,
                        );
                        true
                    },
                    Err(error) => {
                        self.rejected = self.rejected.saturating_add(1);
                        self.send_error(&mut reply, Some(id), quiet, error);
                        false
                    },
                }
            },
            Some(_) => {
                self.reject(&mut reply, reply_id, quiet);
                false
            },
            None => false,
        }
    }

    fn finish_transmission(
        &mut self,
        control: &KittyControl,
        data: &[u8],
        anchor: ImageAnchor,
        store: &mut ImageStore,
        reply: &mut impl FnMut(&[u8]),
    ) -> bool {
        let quiet = control.quiet;
        let reply_id = control.id;
        let decoded = match decode_transmission(control, data) {
            Ok(decoded) => decoded,
            Err(error) => {
                self.rejected = self.rejected.saturating_add(1);
                self.send_error(reply, reply_id, quiet, error);
                return false;
            },
        };
        let image_id = match store.insert_image(control.id, decoded) {
            Ok(id) => id,
            Err(error) => {
                self.rejected = self.rejected.saturating_add(1);
                self.send_error(reply, reply_id, quiet, error);
                return false;
            },
        };
        if control.action == Some('T') {
            let placement_id = control.placement_id.unwrap_or(0);
            match store.place(image_id, placement_id, anchor, control) {
                Ok(()) => {
                    if let Some((image_width, image_height)) =
                        store.image_dimensions(image_id)
                    {
                        self.cursor_advance = Some(CursorAdvance {
                            columns: control.columns,
                            rows: control.rows,
                            image_width,
                            image_height,
                            cursor_control: control.cursor_movement,
                        });
                    }
                },
                Err(error) => {
                    self.rejected = self.rejected.saturating_add(1);
                    self.send_error(reply, reply_id, quiet, error);
                    return true;
                },
            }
        }
        let placement_id = if control.action == Some('T') {
            control.placement_id
        } else {
            None
        };
        self.send_ok(reply, control.id, placement_id, quiet);
        true
    }

    fn handle_delete(
        &mut self,
        control: &KittyControl,
        store: &mut ImageStore,
        reply: &mut impl FnMut(&[u8]),
    ) -> bool {
        let target = control.delete.unwrap_or('a');
        let changed = match target {
            'a' => store.clear_placements(),
            'A' => {
                store.clear();
                true
            },
            'i' => {
                match (control.image_id(), control.placement_id.filter(|p| *p != 0)) {
                    (Some(id), Some(placement_id)) => {
                        store.delete_placement(id, placement_id)
                    },
                    (Some(id), None) => store.delete_placements_for_image(id),
                    _ => false,
                }
            },
            'I' => {
                match (control.image_id(), control.placement_id.filter(|p| *p != 0)) {
                    (Some(id), Some(placement_id)) => {
                        store.delete_placement_and_image(id, placement_id)
                    },
                    (Some(id), None) => store.delete_image(id),
                    _ => false,
                }
            },
            _ => {
                self.reject(reply, control.id, control.quiet);
                return false;
            },
        };
        self.send_ok(reply, control.id, None, control.quiet);
        changed
    }

    fn reject(
        &mut self,
        reply: &mut impl FnMut(&[u8]),
        id: Option<u32>,
        quiet: u32,
    ) {
        self.rejected = self.rejected.saturating_add(1);
        self.send_error(reply, id, quiet, "invalid Kitty graphics command");
    }

    fn send_ok(
        &self,
        reply: &mut impl FnMut(&[u8]),
        id: Option<u32>,
        placement_id: Option<u32>,
        quiet: u32,
    ) {
        if quiet >= 1 {
            return;
        }
        let Some(id) = id.filter(|id| *id != 0) else {
            return;
        };
        let placement = placement_id
            .filter(|id| *id != 0)
            .map(|placement_id| format!(",p={placement_id}"))
            .unwrap_or_default();
        reply(format!("\x1b_Gi={id}{placement};OK\x1b\\").as_bytes());
    }

    fn send_error(
        &self,
        reply: &mut impl FnMut(&[u8]),
        id: Option<u32>,
        quiet: u32,
        reason: &str,
    ) {
        if quiet >= 2 {
            return;
        }
        let Some(id) = id.filter(|id| *id != 0) else {
            return;
        };
        let reason: String = reason
            .chars()
            .filter(|ch| ch.is_ascii_graphic() || *ch == ' ')
            .take(64)
            .collect();
        reply(format!("\x1b_Gi={id};EINVAL:{reason}\x1b\\").as_bytes());
    }
}

fn control_quiet(control: &[u8]) -> u32 {
    for token in control.split(|byte| *byte == b',') {
        if let Some(value) = token.strip_prefix(b"q=") {
            return std::str::from_utf8(value)
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn control_id(control: &[u8]) -> Option<u32> {
    for token in control.split(|byte| *byte == b',') {
        if let Some(value) = token.strip_prefix(b"i=") {
            return parse_u32(value).ok().filter(|id| *id != 0);
        }
    }
    None
}

fn append_chunk(data: &mut Vec<u8>, chunk: &[u8]) -> bool {
    if data.len().saturating_add(chunk.len()) > MAX_ENCODED_BYTES {
        data.clear();
        return false;
    }
    data.extend_from_slice(chunk);
    true
}

#[derive(Default, Clone)]
struct KittyControl {
    action: Option<char>,
    format: Option<u32>,
    transmission: Option<char>,
    compression: Option<char>,
    more: Option<u32>,
    id: Option<u32>,
    placement_id: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    columns: Option<u32>,
    rows: Option<u32>,
    offset_x: i32,
    offset_y: i32,
    delete: Option<char>,
    quiet: u32,
    z_index: i32,
    cursor_movement: Option<u32>,
}

impl KittyControl {
    fn image_id(&self) -> Option<u32> {
        self.id.filter(|id| *id != 0)
    }
}

fn parse_char(value: &[u8]) -> Result<char, &'static str> {
    if value.len() == 1 && value[0].is_ascii_graphic() {
        Ok(value[0] as char)
    } else {
        Err("invalid control character")
    }
}

fn parse_u32(value: &[u8]) -> Result<u32, &'static str> {
    if value.is_empty() || value.len() > 10 {
        return Err("invalid control value");
    }
    let mut parsed = 0u32;
    for byte in value {
        if !byte.is_ascii_digit() {
            return Err("invalid control value");
        }
        parsed = parsed
            .checked_mul(10)
            .and_then(|value| value.checked_add((byte - b'0') as u32))
            .ok_or("control value overflow")?;
    }
    Ok(parsed)
}

fn parse_i32(value: &[u8]) -> Result<i32, &'static str> {
    let (negative, digits) = match value.first() {
        Some(b'-') => (true, &value[1..]),
        Some(b'+') => (false, &value[1..]),
        _ => (false, value),
    };
    if digits.is_empty() || digits.len() > 10 {
        return Err("invalid control value");
    }
    let parsed = parse_u32(digits)?;
    let parsed = i32::try_from(parsed).map_err(|_| "control value overflow")?;
    Ok(if negative { -parsed } else { parsed })
}

fn parse_control(bytes: &[u8]) -> Result<KittyControl, &'static str> {
    let mut control = KittyControl::default();
    if bytes.is_empty() {
        return Ok(control);
    }
    for token in bytes.split(|byte| *byte == b',') {
        if token.is_empty() {
            return Err("empty control token");
        }
        let Some(split) = token.iter().position(|byte| *byte == b'=') else {
            return Err("control token missing value");
        };
        let key = &token[..split];
        let value = &token[split + 1..];
        if key.len() != 1 {
            return Err("invalid control key");
        }
        match key[0] {
            b'a' => control.action = Some(parse_char(value)?),
            b'f' => control.format = Some(parse_u32(value)?),
            b't' => control.transmission = Some(parse_char(value)?),
            b'o' => control.compression = Some(parse_char(value)?),
            b'm' => control.more = Some(parse_u32(value)?),
            b'i' => control.id = Some(parse_u32(value)?),
            b'p' => control.placement_id = Some(parse_u32(value)?),
            b's' => control.width = Some(parse_u32(value)?),
            b'v' => control.height = Some(parse_u32(value)?),
            b'c' => {
                control.columns =
                    Some(parse_u32(value)?.clamp(1, MAX_DISPLAY_CELLS))
            },
            b'r' => {
                control.rows =
                    Some(parse_u32(value)?.clamp(1, MAX_DISPLAY_CELLS))
            },
            b'x' | b'y' => {
                if parse_i32(value)? != 0 {
                    return Err("source cropping is not supported");
                }
            },
            b'X' => control.offset_x = parse_i32(value)?,
            b'Y' => control.offset_y = parse_i32(value)?,
            b'd' => control.delete = Some(parse_char(value)?),
            b'q' => control.quiet = parse_u32(value)?.min(2),
            b'z' => control.z_index = parse_i32(value)?,
            b'C' => control.cursor_movement = Some(parse_u32(value)?),
            // Unknown keys are ignored for forward compatibility with newer
            // Kitty protocol extensions; they do not affect parsing limits.
            _ => {},
        }
    }
    Ok(control)
}

fn check_dimensions(width: u32, height: u32) -> Result<(), &'static str> {
    if width == 0 || height == 0 {
        return Err("image dimensions must be non-zero");
    }
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err("image dimension limit exceeded");
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or("image dimensions overflow")?;
    if pixels > MAX_IMAGE_PIXELS {
        return Err("image pixel limit exceeded");
    }
    Ok(())
}

fn validate_query(
    control: &KittyControl,
    data: &[u8],
) -> Result<(), &'static str> {
    if control.transmission.unwrap_or('d') != 'd' {
        return Err("only direct Kitty transmission is supported");
    }
    let format = control.format.unwrap_or(32);
    match format {
        100 => {
            if control.compression.is_some() {
                return Err("compressed PNG is not supported");
            }
        },
        24 | 32 => {
            if let Some(compression) = control.compression {
                if compression != 'z' {
                    return Err("unsupported image compression");
                }
            }
            if let (Some(width), Some(height)) =
                (control.width, control.height)
            {
                check_dimensions(width, height)?;
            } else if let Some(width) = control.width {
                if width == 0 || width > MAX_IMAGE_DIMENSION {
                    return Err("image dimension limit exceeded");
                }
            } else if let Some(height) = control.height {
                if height == 0 || height > MAX_IMAGE_DIMENSION {
                    return Err("image dimension limit exceeded");
                }
            }
        },
        _ => return Err("unsupported image format"),
    }
    if !data.is_empty() {
        decode_transmission(control, data)?;
    }
    Ok(())
}

fn decode_transmission(
    control: &KittyControl,
    data: &[u8],
) -> Result<DecodedImage, &'static str> {
    if control.transmission.unwrap_or('d') != 'd' {
        return Err("only direct Kitty transmission is supported");
    }
    if data.is_empty() {
        return Err("missing image data");
    }
    let payload = decode_base64(data)?;
    let format = control.format.unwrap_or(32);
    match format {
        100 => {
            if control.compression.is_some() {
                return Err("compressed PNG is not supported");
            }
            decode_png(&payload)
        },
        24 | 32 => {
            let width = control.width.ok_or("raw image width is required")?;
            let height =
                control.height.ok_or("raw image height is required")?;
            check_dimensions(width, height)?;
            let channels = if format == 32 { 4 } else { 3 };
            let expected = (width as usize)
                .checked_mul(height as usize)
                .and_then(|pixels| pixels.checked_mul(channels))
                .ok_or("image dimensions overflow")?;
            let raw = match control.compression {
                None => {
                    if payload.len() != expected {
                        return Err("raw image size mismatch");
                    }
                    payload
                },
                Some('z') => decompress_zlib(&payload, expected)?,
                Some(_) => return Err("unsupported image compression"),
            };
            let pixels = if channels == 4 {
                raw
            } else {
                let mut rgba = Vec::with_capacity(expected / 3 * 4);
                for rgb in raw.as_chunks::<3>().0 {
                    rgba.extend_from_slice(rgb);
                    rgba.push(255);
                }
                rgba
            };
            Ok(DecodedImage {
                width,
                height,
                pixels: Arc::from(pixels),
            })
        },
        _ => Err("unsupported image format"),
    }
}

fn decompress_zlib(
    payload: &[u8],
    expected: usize,
) -> Result<Vec<u8>, &'static str> {
    if expected > MAX_IMAGE_PIXEL_BYTES {
        return Err("image exceeds byte limit");
    }
    let mut decoder = flate2::read::ZlibDecoder::new(payload);
    let mut out = Vec::with_capacity(expected.min(16 * 1024));
    let mut chunk = [0u8; 8192];
    loop {
        let read = decoder
            .read(&mut chunk)
            .map_err(|_| "malformed compressed image")?;
        if read == 0 {
            break;
        }
        if out.len().saturating_add(read) > expected {
            return Err("compressed image exceeds expected size");
        }
        out.extend_from_slice(&chunk[..read]);
    }
    if out.len() != expected {
        return Err("decompressed image size mismatch");
    }
    Ok(out)
}

fn decode_png(payload: &[u8]) -> Result<DecodedImage, &'static str> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(payload));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| "malformed PNG image")?;
    let (width, height) = {
        let info = reader.info();
        if info.animation_control.is_some() || info.frame_control.is_some() {
            return Err("animated PNG is not supported");
        }
        (info.width, info.height)
    };
    check_dimensions(width, height)?;
    let buffer_size = reader
        .output_buffer_size()
        .filter(|size| *size <= MAX_IMAGE_PIXEL_BYTES)
        .ok_or("PNG image exceeds byte limit")?;
    let mut buffer = vec![0u8; buffer_size];
    let frame = reader
        .next_frame(&mut buffer)
        .map_err(|_| "malformed PNG image")?;
    if frame.width != width || frame.height != height {
        return Err("PNG frame dimensions mismatch");
    }
    let pixels = convert_png_pixels(
        &buffer[..frame.buffer_size()],
        width,
        height,
        frame.color_type,
    )?;
    Ok(DecodedImage {
        width,
        height,
        pixels: Arc::from(pixels),
    })
}

fn convert_png_pixels(
    data: &[u8],
    width: u32,
    height: u32,
    color_type: png::ColorType,
) -> Result<Vec<u8>, &'static str> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or("image dimensions overflow")?;
    let expected = pixels.checked_mul(4).ok_or("image dimensions overflow")?;
    match color_type {
        png::ColorType::Rgba => {
            if data.len() != expected {
                return Err("PNG pixel data mismatch");
            }
            Ok(data.to_vec())
        },
        png::ColorType::Rgb => {
            if data.len() != pixels * 3 {
                return Err("PNG pixel data mismatch");
            }
            let mut rgba = Vec::with_capacity(expected);
            for rgb in data.as_chunks::<3>().0 {
                rgba.extend_from_slice(rgb);
                rgba.push(255);
            }
            Ok(rgba)
        },
        png::ColorType::GrayscaleAlpha => {
            if data.len() != pixels * 2 {
                return Err("PNG pixel data mismatch");
            }
            let mut rgba = Vec::with_capacity(expected);
            for pixel in data.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[
                    pixel[0], pixel[0], pixel[0], pixel[1],
                ]);
            }
            Ok(rgba)
        },
        png::ColorType::Grayscale => {
            if data.len() != pixels {
                return Err("PNG pixel data mismatch");
            }
            let mut rgba = Vec::with_capacity(expected);
            for &value in data {
                rgba.extend_from_slice(&[value, value, value, 255]);
            }
            Ok(rgba)
        },
        png::ColorType::Indexed => Err("unexpanded PNG palette"),
    }
}

fn decode_base64(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut encoded_len = 0usize;
    let mut padding = 0usize;
    let mut seen_padding = false;
    for &byte in input {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            seen_padding = true;
            padding += 1;
        } else {
            if seen_padding {
                return Err("malformed base64 padding");
            }
            encoded_len += 1;
        }
    }
    if padding > 2 {
        return Err("malformed base64 padding");
    }
    let total = encoded_len + padding;
    if total % 4 == 1 {
        return Err("truncated base64 payload");
    }
    if padding > 0 && !total.is_multiple_of(4) {
        return Err("malformed base64 padding");
    }
    let mut output = Vec::with_capacity(encoded_len / 4 * 3 + 3);
    let mut accumulator = 0u32;
    let mut bits = 0u8;
    for &byte in input {
        if byte.is_ascii_whitespace() || byte == b'=' {
            continue;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("invalid base64 character"),
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let decoded = ((accumulator >> bits) & 0xff) as u8;
            if output.len() >= MAX_IMAGE_PIXEL_BYTES + 1024 * 1024 {
                return Err("decoded image payload too large");
            }
            output.push(decoded);
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_base64(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0];
            let b1 = *chunk.get(1).unwrap_or(&0);
            let b2 = *chunk.get(2).unwrap_or(&0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            if chunk.len() > 1 {
                out.push(
                    TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char,
                );
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(TABLE[(b2 & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    fn run(data: &[u8], store: &mut ImageStore) -> (Vec<String>, bool) {
        let mut protocol = ImageProtocol::new();
        let mut filter = ImageFilter::new();
        let mut replies = Vec::new();
        let mut changed = false;
        filter.feed(data, |segment| match segment {
            ImageSegment::Text(_) => {},
            ImageSegment::Kitty(payload) => {
                changed |= protocol.handle(
                    payload,
                    ImageAnchor { line: 2, column: 3 },
                    store,
                    |reply| {
                        replies
                            .push(String::from_utf8_lossy(reply).into_owned())
                    },
                );
            },
        });
        (replies, changed)
    }

    fn raw_command(action: char, width: u32, height: u32) -> Vec<u8> {
        let rgba = [255u8, 0, 0, 255, 0, 255, 0, 255];
        let payload = encode_base64(&rgba);
        format!(
            "\x1b_Ga={action},f=32,t=d,i=7,s={width},v={height};{payload}\x1b\\"
        )
        .into_bytes()
    }

    #[test]
    fn filter_preserves_text_and_extracts_kitty_payload() {
        let mut filter = ImageFilter::new();
        let mut text = Vec::new();
        let mut images = Vec::new();
        filter.feed(
            b"before\x1b_Ga=q,i=1\x1b\\after",
            |segment| match segment {
                ImageSegment::Text(bytes) => text.extend_from_slice(bytes),
                ImageSegment::Kitty(payload) => images.push(payload.to_vec()),
            },
        );
        assert_eq!(text, b"beforeafter");
        assert_eq!(images, vec![b"a=q,i=1".to_vec()]);
    }

    #[test]
    fn splits_sequences_across_reads() {
        let mut filter = ImageFilter::new();
        let mut text = Vec::new();
        let mut images = Vec::new();
        for part in [b"a\x1b".as_slice(), b"_Ga=q", b"\x1b\\b"] {
            filter.feed(part, |segment| match segment {
                ImageSegment::Text(bytes) => text.extend_from_slice(bytes),
                ImageSegment::Kitty(payload) => images.push(payload.to_vec()),
            });
        }
        assert_eq!(text, b"ab");
        assert_eq!(images, vec![b"a=q".to_vec()]);
    }

    #[test]
    fn disabled_graphics_keep_apc_state_across_reads() {
        let mut filter = ImageFilter::new();
        let mut text = Vec::new();
        for part in [
            b"before\x1b_Ga=T;secret".as_slice(),
            b"-payload\x1b\\after".as_slice(),
        ] {
            filter.feed(part, |segment| match segment {
                ImageSegment::Text(bytes) => text.extend_from_slice(bytes),
                ImageSegment::Kitty(_) => {},
            });
        }
        assert_eq!(text, b"beforeafter");
    }

    #[test]
    fn transmits_and_places_raw_rgba_image() {
        let mut store = ImageStore::new();
        let (replies, changed) = run(&raw_command('T', 2, 1), &mut store);
        assert!(changed);
        assert!(replies.iter().any(|reply| reply.ends_with(";OK\x1b\\")));
        assert_eq!(store.image_count(), 1);
        assert_eq!(store.placement_count(), 1);
        let images = store.renderables(0, 10, 20);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].image.width, 2);
        assert_eq!(images[0].image.height, 1);
        assert_eq!(images[0].line, 2);
        assert_eq!(images[0].column, 3);
        assert_eq!(images[0].columns, 1);
        assert_eq!(images[0].rows, 1);
    }

    #[test]
    fn decodes_png_image() {
        // 1x1 transparent PNG.
        let png = base64_decode_for_test(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
        );
        let command =
            format!("\x1b_Ga=T,f=100,t=d,i=9;{}\x1b\\", encode_base64(&png));
        let mut store = ImageStore::new();
        let (replies, changed) = run(command.as_bytes(), &mut store);
        assert!(changed, "{replies:?}");
        let images = store.renderables(0, 10, 10);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].image.width, 1);
        assert_eq!(images[0].image.height, 1);
        assert_eq!(images[0].image.pixels.len(), 4);
    }

    #[test]
    fn assembles_chunked_transmission() {
        let rgba = encode_base64(&[
            1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255,
        ]);
        let (first, rest) = rgba.split_at(8);
        let mut data = Vec::new();
        data.extend_from_slice(
            format!("\x1b_Ga=T,f=32,t=d,i=3,s=2,v=2,m=1;{first}\x1b\\")
                .as_bytes(),
        );
        data.extend_from_slice(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes());
        let mut store = ImageStore::new();
        let (_, changed) = run(&data, &mut store);
        assert!(changed);
        assert_eq!(store.image_count(), 1);
        assert_eq!(store.placement_count(), 1);
    }

    #[test]
    fn rejects_malformed_and_oversized_images() {
        let mut store = ImageStore::new();
        let (replies, changed) =
            run(b"\x1b_Ga=T,f=32,t=d,i=31,s=10,v=10;@@@@\x1b\\", &mut store);
        assert!(!changed);
        assert!(replies.iter().any(|reply| reply.contains("EINVAL")));

        let (_, changed) =
            run(&raw_command('T', MAX_IMAGE_DIMENSION + 1, 1), &mut store);
        assert!(!changed);
        assert_eq!(store.image_count(), 0);

        let (_, changed) = run(&raw_command('T', 2, 2), &mut store);
        assert!(!changed);

        let mut huge = Vec::from("\x1b_Ga=t,f=32,t=d,s=1,v=1,m=1;".as_bytes());
        huge.extend(std::iter::repeat_n(b'A', MAX_ENCODED_BYTES + 64));
        huge.extend_from_slice(b"\x1b\\");
        let (_, changed) = run(&huge, &mut store);
        assert!(!changed);
        assert_eq!(store.image_count(), 0);
    }

    #[test]
    fn enforces_store_memory_and_delete() {
        let mut store = ImageStore::new();
        let _ = run(&raw_command('T', 2, 1), &mut store);
        assert_eq!(store.image_count(), 1);
        let (_, changed) = run(b"\x1b_Ga=d,d=a\x1b\\", &mut store);
        assert!(changed);
        assert_eq!(store.image_count(), 1);
        assert_eq!(store.placement_count(), 0);
        assert!(store.total_bytes() > 0);

        let (_, changed) = run(b"\x1b_Ga=d,d=A\x1b\\", &mut store);
        assert!(changed);
        assert_eq!(store.image_count(), 0);
        assert_eq!(store.total_bytes(), 0);
    }

    #[test]
    fn query_replies_ok() {
        let mut store = ImageStore::new();
        let (replies, changed) =
            run(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\", &mut store);
        assert!(!changed);
        assert_eq!(replies, vec!["\x1b_Gi=31;OK\x1b\\".to_owned()]);
    }

    #[test]
    fn query_rejects_unsupported_and_malformed_requests() {
        let mut store = ImageStore::new();
        for command in [
            b"\x1b_Gi=31,a=q,t=f,f=24;AAAA\x1b\\".as_slice(),
            b"\x1b_Gi=31,a=q,t=d,f=99;AAAA\x1b\\".as_slice(),
            b"\x1b_Gi=31,a=q,t=d,f=24;@@@@\x1b\\".as_slice(),
            b"\x1b_Gi=31,a=q,t=d,f=24;AAAA\x1b\\".as_slice(),
            b"\x1b_Gi=31,a=q,t=d,f=24,s=2,v=1;AAAA\x1b\\".as_slice(),
            b"\x1b_Gi=31,a=q,t=d,f=100;AAAA\x1b\\".as_slice(),
        ] {
            let (replies, changed) = run(command, &mut store);
            assert!(!changed);
            assert!(
                replies.iter().any(|reply| reply.contains("EINVAL")),
                "{replies:?}"
            );
        }
    }

    #[test]
    fn query_does_not_cancel_pending_transmission() {
        let rgba = encode_base64(&[1, 2, 3, 255, 4, 5, 6, 255]);
        let (first, rest) = rgba.split_at(8);
        let mut data = Vec::new();
        data.extend_from_slice(
            format!("\x1b_Ga=T,f=32,t=d,i=3,s=2,v=1,m=1;{first}\x1b\\")
                .as_bytes(),
        );
        data.extend_from_slice(
            b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
        );
        data.extend_from_slice(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes());
        let mut store = ImageStore::new();
        let (replies, changed) = run(&data, &mut store);
        assert!(changed, "{replies:?}");
        assert!(replies.iter().any(|reply| reply == "\x1b_Gi=31;OK\x1b\\"));
        assert_eq!(store.image_count(), 1);
    }

    #[test]
    fn id_less_commands_do_not_write_replies() {
        let mut store = ImageStore::new();
        let (replies, changed) = run(
            b"\x1b_Ga=T,f=32,t=d,s=1,v=1;/////w==\x1b\\",
            &mut store,
        );
        assert!(changed);
        assert!(replies.is_empty(), "{replies:?}");
        assert_eq!(store.image_count(), 1);

        let (replies, changed) = run(
            b"\x1b_Ga=T,f=32,t=d,s=1,v=1;@@@@\x1b\\",
            &mut store,
        );
        assert!(!changed);
        assert!(replies.is_empty(), "{replies:?}");

        let (replies, changed) = run(b"\x1b_Ga=d,d=a\x1b\\", &mut store);
        assert!(changed);
        assert!(replies.is_empty(), "{replies:?}");
        assert_eq!(store.image_count(), 1);
        assert_eq!(store.placement_count(), 0);

        let (replies, changed) = run(b"\x1b_Ga=d,d=A\x1b\\", &mut store);
        assert!(changed);
        assert!(replies.is_empty(), "{replies:?}");
        assert_eq!(store.image_count(), 0);
    }

    #[test]
    fn omitted_action_defaults_to_transmit() {
        let payload = encode_base64(&[255, 0, 0, 255, 0, 255, 0, 255]);
        let command = format!(
            "\x1b_Gf=32,t=d,i=8,s=2,v=1;{payload}\x1b\\"
        );
        let mut store = ImageStore::new();
        let (replies, changed) = run(command.as_bytes(), &mut store);
        assert!(changed, "{replies:?}");
        assert_eq!(store.image_count(), 1);
        assert_eq!(store.placement_count(), 0);
        assert_eq!(replies, vec!["\x1b_Gi=8;OK\x1b\\".to_owned()]);
    }

    #[test]
    fn placement_targets_and_default_placement_ids() {
        let mut store = ImageStore::new();
        let transport = encode_base64(&[255, 0, 0, 255]);
        let transmit = format!(
            "\x1b_Ga=t,f=32,t=d,i=10,s=1,v=1;{transport}\x1b\\"
        );
        let (_, changed) = run(transmit.as_bytes(), &mut store);
        assert!(changed);
        let (_, changed) = run(b"\x1b_Ga=p,i=10\x1b\\", &mut store);
        assert!(changed);
        let (_, changed) = run(b"\x1b_Ga=p,i=10\x1b\\", &mut store);
        assert!(changed);
        assert_eq!(store.placement_count(), 2);

        let (_, changed) = run(b"\x1b_Ga=d,d=i,i=10,p=1\x1b\\", &mut store);
        assert!(changed);
        assert_eq!(store.image_count(), 1);
        assert_eq!(store.placement_count(), 1);

        let (replies, changed) = run(b"\x1b_Ga=d,d=c,i=10\x1b\\", &mut store);
        assert!(!changed);
        assert!(replies.iter().any(|reply| reply.contains("EINVAL")));
        assert_eq!(store.image_count(), 1);
        assert_eq!(store.placement_count(), 1);

        let (_, changed) = run(b"\x1b_Ga=d,d=i,i=10\x1b\\", &mut store);
        assert!(changed);
        assert_eq!(store.image_count(), 1);
        assert_eq!(store.placement_count(), 0);

        let (_, changed) = run(b"\x1b_Ga=d,d=I,i=10\x1b\\", &mut store);
        assert!(changed);
        assert_eq!(store.image_count(), 0);
        assert_eq!(store.placement_count(), 0);
    }

    #[test]
    fn placement_ack_includes_placement_id() {
        let mut store = ImageStore::new();
        let transport = encode_base64(&[255, 0, 0, 255]);
        let transmit = format!(
            "\x1b_Ga=t,f=32,t=d,i=10,s=1,v=1;{transport}\x1b\\"
        );
        let _ = run(transmit.as_bytes(), &mut store);
        let (replies, changed) =
            run(b"\x1b_Ga=p,i=10,p=5\x1b\\", &mut store);
        assert!(changed);
        assert_eq!(
            replies,
            vec!["\x1b_Gi=10,p=5;OK\x1b\\".to_owned()]
        );
    }

    #[test]
    fn subcell_offsets_and_source_crop_validation() {
        let mut store = ImageStore::new();
        let payload = encode_base64(&[255, 0, 0, 255, 0, 255, 0, 255]);
        let command = format!(
            "\x1b_Ga=T,f=32,t=d,i=7,s=2,v=1,X=5,Y=6;{payload}\x1b\\"
        );
        let (replies, changed) = run(command.as_bytes(), &mut store);
        assert!(changed, "{replies:?}");
        let images = store.renderables(0, 10, 10);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].column, 3);
        assert_eq!(images[0].line, 2);
        assert_eq!(images[0].offset_x, 5);
        assert_eq!(images[0].offset_y, 6);

        let cropped = format!(
            "\x1b_Ga=T,f=32,t=d,i=8,s=2,v=1,x=1;{payload}\x1b\\"
        );
        let (replies, changed) = run(cropped.as_bytes(), &mut store);
        assert!(!changed);
        assert!(replies.iter().any(|reply| reply.contains("EINVAL")));
    }

    #[test]
    fn retransmission_clears_old_placements() {
        let mut store = ImageStore::new();
        let transport = encode_base64(&[255, 0, 0, 255]);
        let transmit = format!(
            "\x1b_Ga=t,f=32,t=d,i=10,s=1,v=1;{transport}\x1b\\"
        );
        let (_, changed) = run(transmit.as_bytes(), &mut store);
        assert!(changed);
        let (_, changed) = run(b"\x1b_Ga=p,i=10\x1b\\", &mut store);
        assert!(changed);
        let (_, changed) = run(transmit.as_bytes(), &mut store);
        assert!(changed);
        assert_eq!(store.placement_count(), 0);
    }

    #[test]
    fn monotonic_scroll_tracks_capped_scrollback() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{
            Processor, StdSyncHandler,
        };

        let config = Config {
            scrolling_history: 4,
            ..Config::default()
        };
        let mut term = Term::new(config, &TermSize::new(8, 4), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        let images =
            std::sync::Arc::new(std::sync::Mutex::new(ImageStore::new()));
        let enabled = std::sync::atomic::AtomicBool::new(true);
        let mut region = crate::pty_loop::ScrollRegion::default();
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\n",
        );
        assert_eq!(term.grid().history_size(), 4);

        let mut store = ImageStore::new();
        let offset = {
            let mut shared = images.lock().unwrap();
            shared.observe_grid(term.grid())
        };
        let cursor = term.grid().cursor.point;
        let payload = format!(
            "a=T,f=32,t=d,i=7,s=2,v=1;{}",
            encode_base64(&[255, 0, 0, 255, 0, 255, 0, 255])
        );
        let mut protocol = ImageProtocol::new();
        let changed = protocol.handle(
            payload.as_bytes(),
            ImageAnchor {
                line: (offset + i64::from(cursor.line.0)) as i32,
                column: cursor.column.0,
            },
            &mut store,
            |_| {},
        );
        assert!(changed);
        let before = store.renderables(offset, 10, 10);
        assert_eq!(before[0].line, cursor.line.0);

        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"x\r\nx\r\n",
        );
        assert_eq!(term.grid().history_size(), 4);
        let offset = {
            let mut shared = images.lock().unwrap();
            shared.observe_grid(term.grid())
        };
        let after = store.renderables(offset, 10, 10);
        assert_eq!(after[0].line, cursor.line.0 - 2);
    }

    #[test]
    fn bottom_row_wrap_advances_image_anchors_with_capped_scrollback() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let config = Config {
            scrolling_history: 4,
            ..Config::default()
        };
        let mut term = Term::new(config, &TermSize::new(8, 4), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        let images =
            std::sync::Arc::new(std::sync::Mutex::new(ImageStore::new()));
        let enabled = std::sync::atomic::AtomicBool::new(true);
        let mut region = crate::pty_loop::ScrollRegion::default();
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\n",
        );
        parser.advance(&mut term, b"\x1b[4;8H");
        let initial_offset = {
            let mut store = images.lock().unwrap();
            let offset = store.observe_grid(term.grid());
            let cursor = term.grid().cursor.point;
            assert!(ImageProtocol::new().handle(
                b"a=T,f=32,t=d,i=7,s=1,v=1;/////w==",
                ImageAnchor {
                    line: (offset + i64::from(cursor.line.0)) as i32,
                    column: cursor.column.0,
                },
                &mut store,
                |_| {},
            ));
            offset
        };
        assert_eq!(
            images.lock().unwrap().renderables(initial_offset, 10, 10)[0].line,
            3
        );

        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"ab",
        );
        assert_eq!(term.grid().history_size(), 4);
        let mut shared = images.lock().unwrap();
        let offset = shared.observe_grid(term.grid());
        assert_eq!(offset, initial_offset + 1);
        assert_eq!(shared.renderables(offset, 10, 10)[0].line, 2);
    }

    #[test]
    fn csi_scroll_commands_advance_image_anchors_with_capped_scrollback() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let config = Config {
            scrolling_history: 4,
            ..Config::default()
        };
        let mut term = Term::new(config, &TermSize::new(8, 4), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        let images =
            std::sync::Arc::new(std::sync::Mutex::new(ImageStore::new()));
        let enabled = std::sync::atomic::AtomicBool::new(true);
        let mut region = crate::pty_loop::ScrollRegion::default();
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\n",
        );
        parser.advance(&mut term, b"\x1b[4;1H");
        let initial_offset = {
            let mut store = images.lock().unwrap();
            let offset = store.observe_grid(term.grid());
            let cursor = term.grid().cursor.point;
            assert!(ImageProtocol::new().handle(
                b"a=T,f=32,t=d,i=7,s=1,v=1;/////w==",
                ImageAnchor {
                    line: (offset + i64::from(cursor.line.0)) as i32,
                    column: cursor.column.0,
                },
                &mut store,
                |_| {},
            ));
            offset
        };

        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[S",
        );
        {
            let mut shared = images.lock().unwrap();
            let offset = shared.observe_grid(term.grid());
            assert_eq!(offset, initial_offset + 1);
            assert_eq!(shared.renderables(offset, 10, 10)[0].line, 2);
        }
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[T",
        );
        let mut shared = images.lock().unwrap();
        let offset = shared.observe_grid(term.grid());
        assert_eq!(offset, initial_offset + 1);
        assert_eq!(shared.renderables(offset, 10, 10)[0].line, 3);
        assert_eq!(term.grid().history_size(), 4);
    }

    #[test]
    fn csi_insert_delete_reverse_advance_image_anchors_with_capped_scrollback()
    {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let config = Config {
            scrolling_history: 4,
            ..Config::default()
        };
        let mut term = Term::new(config, &TermSize::new(8, 4), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        let images =
            std::sync::Arc::new(std::sync::Mutex::new(ImageStore::new()));
        let enabled = std::sync::atomic::AtomicBool::new(true);
        let mut region = crate::pty_loop::ScrollRegion::default();
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\n",
        );
        parser.advance(&mut term, b"\x1b[4;1H");
        let initial_offset = {
            let mut store = images.lock().unwrap();
            let offset = store.observe_grid(term.grid());
            let cursor = term.grid().cursor.point;
            assert!(ImageProtocol::new().handle(
                b"a=T,f=32,t=d,i=7,s=1,v=1;/////w==",
                ImageAnchor {
                    line: (offset + i64::from(cursor.line.0)) as i32,
                    column: cursor.column.0,
                },
                &mut store,
                |_| {},
            ));
            offset
        };
        parser.advance(&mut term, b"\x1b[1;1H");

        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[L",
        );
        {
            let mut store = images.lock().unwrap();
            let offset = store.observe_grid(term.grid());
            assert_eq!(offset, initial_offset);
            assert_eq!(store.renderables(offset, 10, 10)[0].line, 4);
        }
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[M",
        );
        {
            let mut store = images.lock().unwrap();
            let offset = store.observe_grid(term.grid());
            assert_eq!(offset, initial_offset + 1);
            assert_eq!(store.renderables(offset, 10, 10)[0].line, 3);
        }
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1bM",
        );
        let mut store = images.lock().unwrap();
        let offset = store.observe_grid(term.grid());
        assert_eq!(offset, initial_offset + 1);
        assert_eq!(store.renderables(offset, 10, 10)[0].line, 4);
        assert_eq!(term.grid().history_size(), 4);
    }

    #[test]
    fn image_cursor_advance_moves_down_when_fitting_horizontally() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let mut term =
            Term::new(Config::default(), &TermSize::new(20, 10), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();

        // A 3-column, 2-row placement fits on the current row, so the
        // cursor must move right by the columns and down by the rows.
        parser.advance(&mut term, b"\x1b[1;1H");
        crate::pty_loop::advance_cursor(&mut term, 3, 2);
        let point = term.grid().cursor.point;
        assert_eq!(point.column.0, 3);
        assert_eq!(point.line.0, 2);

        // Overflowing the row wraps to column 0 and still moves down.
        parser.advance(&mut term, b"\x1b[3;18H");
        crate::pty_loop::advance_cursor(&mut term, 5, 2);
        let point = term.grid().cursor.point;
        assert_eq!(point.column.0, 0);
        assert_eq!(point.line.0, 4);
    }

    #[test]
    fn alt_screen_text_does_not_move_image_scroll_offset() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let mut term =
            Term::new(Config::default(), &TermSize::new(8, 4), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        let images = std::sync::Arc::new(std::sync::Mutex::new(ImageStore::new()));
        let enabled = std::sync::atomic::AtomicBool::new(true);

        parser.advance(&mut term, b"\x1b[?1049h");
        let mut region = crate::pty_loop::ScrollRegion::default();
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\n",
        );
        let shared = images.lock().unwrap();
        assert_eq!(shared.scroll.offset, 0);
    }

    #[test]
    fn filters_many_apc_sequences_without_recursion() {
        let mut filter = ImageFilter::new();
        let count = 50_000;
        let sequence = b"\x1b_Ga=q\x1b\\";
        let mut data = Vec::with_capacity(sequence.len() * count);
        for _ in 0..count {
            data.extend_from_slice(sequence);
        }
        let mut images = 0usize;
        let mut text = 0usize;
        filter.feed(&data, |segment| match segment {
            ImageSegment::Text(bytes) => text += bytes.len(),
            ImageSegment::Kitty(payload) => {
                assert_eq!(payload, b"a=q");
                images += 1;
            },
        });
        assert_eq!(images, count);
        assert_eq!(text, 0);
    }

    #[test]
    fn rejects_animated_png() {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_animated(2, 0).unwrap();
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255, 0, 0, 255]).unwrap();
            writer.write_image_data(&[0, 255, 0, 255]).unwrap();
            writer.finish().unwrap();
        }
        let command =
            format!("\x1b_Ga=T,f=100,t=d,i=9;{}\x1b\\", encode_base64(&bytes));
        let mut store = ImageStore::new();
        let (replies, changed) = run(command.as_bytes(), &mut store);
        assert!(!changed);
        assert!(
            replies.iter().any(|reply| reply.contains("animated PNG")),
            "{replies:?}"
        );
        assert_eq!(store.image_count(), 0);
    }

    #[test]
    fn alternate_screen_rejection_replies_unless_quiet() {
        let mut protocol = ImageProtocol::new();
        let mut replies = Vec::new();
        protocol.reject_alt_screen(b"a=T,f=32,t=d,i=7;AAAA", |reply| {
            replies.push(String::from_utf8_lossy(reply).into_owned())
        });
        assert_eq!(
            replies,
            vec![concat!(
                "\x1b_Gi=7;EINVAL:graphics not supported on ",
                "alternate screen\x1b\\"
            )
            .to_owned()]
        );
        assert_eq!(protocol.rejected_count(), 1);

        let mut quiet = Vec::new();
        protocol.reject_alt_screen(b"a=T,i=7,q=2;AAAA", |reply| {
            quiet.push(reply.to_vec())
        });
        assert!(quiet.is_empty());
    }

    #[test]
    fn cursor_advance_waits_for_cell_metrics() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let mut term =
            Term::new(Config::default(), &TermSize::new(20, 10), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        parser.advance(&mut term, b"\x1b[1;1H");
        let advance = CursorAdvance {
            columns: None,
            rows: None,
            image_width: 30,
            image_height: 40,
            cursor_control: Some(0),
        };
        crate::pty_loop::apply_cursor_advance(&mut term, advance, 0);
        assert_eq!(term.grid().cursor.point.column.0, 0);
        assert_eq!(term.grid().cursor.point.line.0, 0);

        crate::pty_loop::apply_cursor_advance(
            &mut term,
            advance,
            (10u64 << 32) | 20,
        );
        assert_eq!(term.grid().cursor.point.column.0, 3);
        assert_eq!(term.grid().cursor.point.line.0, 2);
    }

    #[test]
    fn history_growth_is_not_overcounted_by_screen_match() {
        let prev = vec![1u64, 2, 3, 4];
        let current = vec![3u64, 4, 3, 4];
        assert_eq!(screen_scroll_delta(&prev, &current), 2);
        assert_eq!(scroll_delta(0, &prev, 1, &current), 1);
    }

    #[test]
    fn scroll_delta_never_goes_negative_when_history_shrinks() {
        let rows = vec![1u64, 2, 3, 4];
        assert_eq!(scroll_delta(4, &rows, 1, &rows), 0);
    }

    #[test]
    fn newlines_in_control_strings_do_not_scroll_images() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let mut term =
            Term::new(Config::default(), &TermSize::new(16, 4), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        let images =
            std::sync::Arc::new(std::sync::Mutex::new(ImageStore::new()));
        let enabled = std::sync::atomic::AtomicBool::new(true);
        let mut region = crate::pty_loop::ScrollRegion::default();
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[4;1H\x1b]0;title\nstill title\x07\x1bPq\npayload\x1b\\",
        );
        let shared = images.lock().unwrap();
        assert_eq!(shared.scroll.offset, 0);
        assert_eq!(term.grid().history_size(), 0);
    }

    #[test]
    fn partial_scroll_region_does_not_move_full_screen_offset() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let mut term =
            Term::new(Config::default(), &TermSize::new(8, 4), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        let images =
            std::sync::Arc::new(std::sync::Mutex::new(ImageStore::new()));
        let enabled = std::sync::atomic::AtomicBool::new(true);
        let mut region = crate::pty_loop::ScrollRegion::default();
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[2;4r\x1b[4;1H\n",
        );
        let offset = images.lock().unwrap().scroll.offset;
        assert_eq!(offset, 0);

        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[r\x1b[4;1H\n",
        );
        let offset = images.lock().unwrap().scroll.offset;
        assert_eq!(offset, 1);
    }

    #[test]
    fn mid_chunk_alt_screen_transitions_isolate_image_scroll() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::{test::TermSize, Config, Term};
        use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

        let mut term =
            Term::new(Config::default(), &TermSize::new(8, 4), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        let images =
            std::sync::Arc::new(std::sync::Mutex::new(ImageStore::new()));
        let enabled = std::sync::atomic::AtomicBool::new(true);
        let mut region = crate::pty_loop::ScrollRegion::default();
        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[4;1H\n\x1b[?1049h\n\n\n\n\n",
        );
        assert_eq!(images.lock().unwrap().scroll.offset, 1);
        assert!(term
            .mode()
            .contains(alacritty_terminal::term::TermMode::ALT_SCREEN));

        crate::pty_loop::advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[?1049l\x1b[4;1H\n",
        );
        assert_eq!(images.lock().unwrap().scroll.offset, 2);
    }

    #[test]
    fn capacity_limits_evict_oldest_images_and_placements() {
        let mut store = ImageStore::new();
        let pixels = encode_base64(&[255, 0, 0, 255, 0, 255, 0, 255]);
        for id in 1..=(MAX_IMAGES as u32 + 1) {
            let command =
                format!("\x1b_Ga=T,f=32,t=d,i={id},s=2,v=1;{pixels}\x1b\\");
            let (_, changed) = run(command.as_bytes(), &mut store);
            assert!(changed);
        }
        assert_eq!(store.image_count(), MAX_IMAGES);
        assert_eq!(store.placement_count(), MAX_IMAGES);
        assert!(!store.images.contains_key(&1));
        assert!(store.images.contains_key(&(MAX_IMAGES as u32 + 1)));

        let mut store = ImageStore::new();
        let transmit = format!("\x1b_Ga=t,f=32,t=d,i=9,s=2,v=1;{pixels}\x1b\\");
        let (_, changed) = run(transmit.as_bytes(), &mut store);
        assert!(changed);
        for placement_id in 1..=(MAX_PLACEMENTS as u32 + 1) {
            let command = format!("\x1b_Ga=p,i=9,p={placement_id}\x1b\\");
            let (_, changed) = run(command.as_bytes(), &mut store);
            assert!(changed);
        }
        assert_eq!(store.placement_count(), MAX_PLACEMENTS);
        assert!(!store.placements.contains_key(&(9, 1)));
        assert!(store
            .placements
            .contains_key(&(9, MAX_PLACEMENTS as u32 + 1)));
    }

    fn base64_decode_for_test(input: &str) -> Vec<u8> {
        decode_base64(input.as_bytes()).unwrap()
    }
}
