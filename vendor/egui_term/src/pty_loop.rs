//! PTY event loop used by the vendored widget.
//!
//! This mirrors alacritty_terminal's event loop so the opt-in Kitty graphics
//! filter can inspect raw PTY bytes and act at the exact cursor position while
//! the terminal is locked. The rest of the behavior (writes, resize, child
//! exit, synchronized-update timeouts) follows the upstream loop.

use crate::image::{
    ImageAnchor, ImageFilter, ImageProtocol, ImageSegment, ImageStore,
};
use alacritty_terminal::event::{
    Event, EventListener, Notify, OnResize, WindowSize,
};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::Term;
use alacritty_terminal::tty::{self, ChildEvent, EventedPty, EventedReadWrite};
use alacritty_terminal::vte::ansi::{Handler, Processor, StdSyncHandler};
use polling::{Event as PollingEvent, Events, PollMode, Poller};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const READ_BUFFER_SIZE: usize = 0x10_0000;
const MAX_LOCKED_READ: usize = u16::MAX as usize;

// alacritty_terminal 0.26 registers PTY events with these keys internally.
#[cfg(windows)]
const CHILD_EVENT_TOKEN: usize = 1;
#[cfg(windows)]
const READ_WRITE_TOKEN: usize = 2;
#[cfg(not(windows))]
const CHILD_EVENT_TOKEN: usize = 1;
#[cfg(not(windows))]
const READ_WRITE_TOKEN: usize = 0;

pub(crate) enum LoopMsg {
    Input(Cow<'static, [u8]>),
    Resize(WindowSize),
    Shutdown,
}

#[derive(Clone)]
pub(crate) struct LoopNotifier {
    tx: Sender<LoopMsg>,
    poller: Arc<Poller>,
}

impl LoopNotifier {
    pub(crate) fn send(&self, msg: LoopMsg) -> bool {
        if self.tx.send(msg).is_ok() {
            let _ = self.poller.notify();
            true
        } else {
            false
        }
    }
}

impl Notify for LoopNotifier {
    fn notify<B>(&self, bytes: B)
    where
        B: Into<Cow<'static, [u8]>>,
    {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            let _ = self.send(LoopMsg::Input(bytes));
        }
    }
}

impl OnResize for LoopNotifier {
    fn on_resize(&mut self, window_size: WindowSize) {
        let _ = self.send(LoopMsg::Resize(window_size));
    }
}

struct LoopReceiver {
    rx: Receiver<LoopMsg>,
    peeked: Option<LoopMsg>,
}

impl LoopReceiver {
    fn new(rx: Receiver<LoopMsg>) -> Self {
        Self { rx, peeked: None }
    }

    fn has_pending(&mut self) -> bool {
        if self.peeked.is_none() {
            self.peeked = self.rx.try_recv().ok();
        }
        self.peeked.is_some()
    }

    fn recv(&mut self) -> Option<LoopMsg> {
        if self.peeked.is_some() {
            return self.peeked.take();
        }
        match self.rx.try_recv() {
            Ok(msg) => Some(msg),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(LoopMsg::Shutdown),
        }
    }
}

struct Writing {
    source: Cow<'static, [u8]>,
    written: usize,
}

impl Writing {
    fn new(source: Cow<'static, [u8]>) -> Self {
        Self { source, written: 0 }
    }

    fn advance(&mut self, count: usize) {
        self.written += count;
    }

    fn remaining(&self) -> &[u8] {
        &self.source[self.written..]
    }

    fn finished(&self) -> bool {
        self.written >= self.source.len()
    }
}

struct LoopState {
    write_list: VecDeque<Cow<'static, [u8]>>,
    writing: Option<Writing>,
    parser: Processor<StdSyncHandler>,
    filter: ImageFilter,
    protocol: ImageProtocol,
}

impl Default for LoopState {
    fn default() -> Self {
        Self {
            write_list: VecDeque::new(),
            writing: None,
            parser: Processor::new(),
            filter: ImageFilter::new(),
            protocol: ImageProtocol::new(),
        }
    }
}

impl LoopState {
    fn ensure_next(&mut self) {
        if self.writing.is_none() {
            self.writing = self.write_list.pop_front().map(Writing::new);
        }
    }

    fn take_current(&mut self) -> Option<Writing> {
        self.writing.take()
    }

    fn needs_write(&self) -> bool {
        self.writing.is_some() || !self.write_list.is_empty()
    }
}

pub(crate) fn spawn<U: EventListener + Clone + Send + 'static>(
    name: String,
    term: Arc<FairMutex<Term<U>>>,
    event_proxy: U,
    mut pty: tty::Pty,
    images: Arc<Mutex<ImageStore>>,
    images_enabled: Arc<AtomicBool>,
    cell_metrics: Arc<AtomicU64>,
) -> io::Result<LoopNotifier> {
    let poll = Arc::new(Poller::new()?);
    let (tx, rx) = mpsc::channel();
    let notifier = LoopNotifier {
        tx: tx.clone(),
        poller: poll.clone(),
    };
    let loop_notifier = notifier.clone();
    std::thread::Builder::new().name(name).spawn(move || {
        let mut state = LoopState::default();
        let mut rx = LoopReceiver::new(rx);
        let mut buf = vec![0u8; READ_BUFFER_SIZE];
        let poll_opts = PollMode::Level;
        let mut interest = PollingEvent::readable(0);
        if let Err(err) = unsafe { pty.register(&poll, interest, poll_opts) } {
            log::error!("PTY event loop registration error: {err}");
            return;
        }
        let mut events =
            Events::with_capacity(NonZeroUsize::new(1024).unwrap());
        'event_loop: loop {
            let handler = state.parser.sync_timeout();
            let timeout = handler.sync_timeout().map(|deadline| {
                deadline.saturating_duration_since(Instant::now())
            });
            events.clear();
            if let Err(err) = poll.wait(&mut events, timeout) {
                if err.kind() == ErrorKind::Interrupted {
                    continue;
                }
                log::error!("PTY event loop polling error: {err}");
                break;
            }
            if events.is_empty() && !rx.has_pending() {
                state.parser.stop_sync(&mut *term.lock());
                event_proxy.send_event(Event::Wakeup);
                continue;
            }
            if !drain_channel(&mut state, &mut rx, &mut pty) {
                break;
            }
            for event in events.iter() {
                match event.key {
                    CHILD_EVENT_TOKEN => {
                        if let Some(ChildEvent::Exited(status)) =
                            pty.next_child_event()
                        {
                            if let Some(status) = status {
                                event_proxy
                                    .send_event(Event::ChildExit(status));
                            }
                            term.lock().exit();
                            event_proxy.send_event(Event::Wakeup);
                            break 'event_loop;
                        }
                    },
                    READ_WRITE_TOKEN => {
                        if event.is_interrupt() {
                            continue;
                        }
                        if event.readable {
                            if let Err(err) = pty_read(
                                &mut state,
                                &mut pty,
                                &term,
                                &event_proxy,
                                &mut buf,
                                &images,
                                &images_enabled,
                                &cell_metrics,
                                &loop_notifier,
                            ) {
                                // On Linux, a read on the master side of a
                                // PTY can fail with EIO after the child
                                // hangs up; wait for the exit event.
                                #[cfg(target_os = "linux")]
                                if err.raw_os_error() == Some(5) {
                                    continue;
                                }
                                log::error!(
                                    "Error reading from PTY event loop: {err}"
                                );
                                break 'event_loop;
                            }
                        }
                        if event.writable
                            && pty_write(&mut state, &mut pty).is_err()
                        {
                            log::error!("Error writing to PTY event loop");
                            break 'event_loop;
                        }
                    },
                    _ => {},
                }
            }
            let needs_write = state.needs_write();
            if needs_write != interest.writable {
                interest.writable = needs_write;
                if let Err(err) = pty.reregister(&poll, interest, poll_opts) {
                    log::error!("PTY event loop reregister error: {err}");
                    break 'event_loop;
                }
            }
        }
        let _ = pty.deregister(&poll);
    })?;
    Ok(notifier)
}

fn drain_channel(
    state: &mut LoopState,
    rx: &mut LoopReceiver,
    pty: &mut tty::Pty,
) -> bool {
    while let Some(msg) = rx.recv() {
        match msg {
            LoopMsg::Input(input) => state.write_list.push_back(input),
            LoopMsg::Resize(window_size) => pty.on_resize(window_size),
            LoopMsg::Shutdown => return false,
        }
    }
    true
}

fn write_closed(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::WouldBlock | ErrorKind::Interrupted
    )
}

fn pty_write(state: &mut LoopState, pty: &mut tty::Pty) -> io::Result<()> {
    state.ensure_next();
    'write_many: while let Some(mut current) = state.take_current() {
        loop {
            match pty.writer().write(current.remaining()) {
                Ok(0) => {
                    state.writing = Some(current);
                    break 'write_many;
                },
                Ok(written) => {
                    current.advance(written);
                    if current.finished() {
                        state.ensure_next();
                        break;
                    }
                },
                Err(err) => {
                    state.writing = Some(current);
                    if write_closed(&err) {
                        break 'write_many;
                    }
                    return Err(err);
                },
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn pty_read<U: EventListener + Clone + Send + 'static>(
    state: &mut LoopState,
    pty: &mut tty::Pty,
    term: &Arc<FairMutex<Term<U>>>,
    event_proxy: &U,
    buf: &mut [u8],
    images: &Arc<Mutex<ImageStore>>,
    images_enabled: &Arc<AtomicBool>,
    cell_metrics: &Arc<AtomicU64>,
    notifier: &LoopNotifier,
) -> io::Result<()> {
    let mut unprocessed = 0;
    let mut processed = 0;
    let _lease = Some(term.lease());
    let mut terminal_guard = None;
    loop {
        match pty.reader().read(&mut buf[unprocessed..]) {
            Ok(0) if unprocessed == 0 => break,
            Ok(got) => unprocessed += got,
            Err(err) => match err.kind() {
                ErrorKind::Interrupted | ErrorKind::WouldBlock => {
                    if unprocessed == 0 {
                        break;
                    }
                },
                _ => return Err(err),
            },
        }
        if terminal_guard.is_none() {
            let guard = match term.try_lock_unfair() {
                Some(guard) => guard,
                None if unprocessed >= READ_BUFFER_SIZE => term.lock_unfair(),
                None => continue,
            };
            terminal_guard = Some(guard);
        }
        let guard = terminal_guard.as_mut().expect("terminal lock initialized");
        let mut image_changed = false;
        let enabled = images_enabled.load(Ordering::Relaxed);
        if enabled {
            let LoopState {
                parser,
                filter,
                protocol,
                ..
            } = &mut *state;
            let term_ref: &mut Term<U> = guard;
            filter.feed(&buf[..unprocessed], |segment| match segment {
                ImageSegment::Text(bytes) => advance_text(
                    parser,
                    term_ref,
                    images,
                    images_enabled,
                    bytes,
                ),
                ImageSegment::Kitty(payload) => {
                    // Alternate-screen programs do not own the main screen's
                    // image store. Reject their graphics so the main screen
                    // keeps its images and clients get an explicit error.
                    if term_ref.mode().contains(
                        alacritty_terminal::term::TermMode::ALT_SCREEN,
                    ) {
                        let mut replies = Vec::new();
                        protocol.reject_alt_screen(payload, |reply| {
                            replies.push(reply.to_vec());
                        });
                        for reply in replies {
                            notifier.notify(reply);
                        }
                        return;
                    }
                    let mut store = match images.lock() {
                        Ok(store) => store,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if !images_enabled.load(Ordering::Relaxed) {
                        store.clear();
                        return;
                    }
                    let scroll_offset = store.observe_grid(term_ref.grid());
                    let anchor = {
                        let grid = term_ref.grid();
                        let cursor = grid.cursor.point;
                        ImageAnchor {
                            line: (scroll_offset + i64::from(cursor.line.0))
                                .clamp(i32::MIN as i64, i32::MAX as i64)
                                as i32,
                            column: cursor.column.0,
                        }
                    };
                    let mut replies = Vec::new();
                    let changed =
                        protocol.handle(payload, anchor, &mut store, |reply| {
                            replies.push(reply.to_vec());
                        });
                    drop(store);
                    for reply in replies {
                        notifier.notify(reply);
                    }
                    if let Some(advance) = protocol.take_cursor_advance() {
                        apply_cursor_advance(
                            term_ref,
                            advance,
                            cell_metrics.load(Ordering::Relaxed),
                        );
                    }
                    image_changed |= changed;
                },
            });
        } else {
            state.filter.reset();
            state.protocol.reset_pending();
            state.parser.advance(&mut **guard, &buf[..unprocessed]);
        }
        if image_changed {
            event_proxy.send_event(Event::Wakeup);
        }
        processed += unprocessed;
        unprocessed = 0;
        if processed >= MAX_LOCKED_READ {
            break;
        }
    }
    if state.parser.sync_bytes_count() < processed && processed > 0 {
        event_proxy.send_event(Event::Wakeup);
    }
    Ok(())
}

fn observe_images<U: EventListener>(
    images: &Arc<Mutex<ImageStore>>,
    images_enabled: &AtomicBool,
    term: &Term<U>,
) {
    if !images_enabled.load(Ordering::Relaxed) {
        return;
    }
    let mut store = match images.lock() {
        Ok(store) => store,
        Err(poisoned) => poisoned.into_inner(),
    };
    if images_enabled.load(Ordering::Relaxed) {
        store.observe_grid(term.grid());
    }
}

fn record_images_scroll<U: EventListener>(
    images: &Arc<Mutex<ImageStore>>,
    images_enabled: &AtomicBool,
    term: &Term<U>,
    lines: i64,
) {
    if !images_enabled.load(Ordering::Relaxed) {
        return;
    }
    let mut store = match images.lock() {
        Ok(store) => store,
        Err(poisoned) => poisoned.into_inner(),
    };
    if images_enabled.load(Ordering::Relaxed) {
        store.record_scroll(term.grid(), lines);
    }
}

pub(crate) fn advance_text<U: EventListener>(
    parser: &mut Processor<StdSyncHandler>,
    term: &mut Term<U>,
    images: &Arc<Mutex<ImageStore>>,
    images_enabled: &AtomicBool,
    bytes: &[u8],
) {
    // Full-screen applications own the alternate screen and must not move
    // the main screen's image scroll offset or placements.
    if term
        .mode()
        .contains(alacritty_terminal::term::TermMode::ALT_SCREEN)
    {
        parser.advance(term, bytes);
        return;
    }
    let mut start = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        if byte != b'\n' {
            continue;
        }
        if index > start {
            parser.advance(term, &bytes[start..index]);
        }
        // Observe the grid once at the end of the text segment instead of
        // before and after every newline: that keeps the image lock and
        // full-screen row hashing off the per-newline hot path. A linefeed
        // on the bottom row is recorded directly so repeated identical rows
        // still advance even with capped scrollback.
        let scrolls = term.grid().cursor.point.line.0 + 1
            >= term.screen_lines() as i32;
        parser.advance(term, &bytes[index..index + 1]);
        if scrolls {
            record_images_scroll(images, images_enabled, term, 1);
        }
        start = index + 1;
    }
    if start < bytes.len() {
        parser.advance(term, &bytes[start..]);
    }
    observe_images(images, images_enabled, term);
}

/// Applies a Kitty cursor movement once real cell metrics are known. Before
/// the first resize the packed metrics are zero, so the cursor is left alone
/// instead of assuming a 1x1 cell size.
pub(crate) fn apply_cursor_advance<U: EventListener>(
    term: &mut Term<U>,
    advance: crate::image::CursorAdvance,
    packed_cell_metrics: u64,
) {
    if advance.cursor_control == Some(1) || packed_cell_metrics == 0 {
        return;
    }
    let cell_width = ((packed_cell_metrics >> 32) as u32).max(1);
    let cell_height = (packed_cell_metrics as u32).max(1);
    let (columns, rows) = crate::image::display_cells(
        advance.image_width,
        advance.image_height,
        advance.columns,
        advance.rows,
        cell_width,
        cell_height,
    );
    advance_cursor(term, columns as usize, rows as usize);
}

pub(crate) fn advance_cursor<U: EventListener>(
    term: &mut Term<U>,
    columns: usize,
    rows: usize,
) {
    let columns = columns.clamp(1, crate::image::MAX_DISPLAY_CELLS as usize);
    let rows = rows.clamp(1, crate::image::MAX_DISPLAY_CELLS as usize);
    let start = term.grid().cursor.point.column.0;
    let screen_columns = term.columns();
    let next_column = start.saturating_add(columns);
    if next_column < screen_columns {
        Handler::goto_col(term, next_column);
    } else {
        Handler::carriage_return(term);
    }
    for _ in 0..rows {
        Handler::linefeed(term);
    }
}
