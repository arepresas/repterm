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
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::tty::{self, ChildEvent};
use alacritty_terminal::vte::ansi::cursor_icon::CursorIcon;
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler,
    Hyperlink, KeyboardModes, KeyboardModesApplyBehavior, LineClearMode, Mode,
    ModifyOtherKeys, NamedPrivateMode, PrivateMode, Processor, Rgb,
    ScpCharPath, ScpUpdateMode, StandardCharset, StdSyncHandler,
    TabulationClearMode,
};
use polling::{Event as PollingEvent, Events, PollMode, Poller};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use unicode_width::UnicodeWidthChar;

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

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScrollRegion {
    start: i32,
    end: i32,
    lines: usize,
    columns: usize,
}

impl ScrollRegion {
    fn sync(&mut self, lines: usize, columns: usize) {
        if self.lines != lines || self.columns != columns {
            self.lines = lines;
            self.columns = columns;
            self.reset();
        }
    }

    fn reset(&mut self) {
        self.start = 0;
        self.end = self.lines as i32;
    }

    fn set(&mut self, top: usize, bottom: Option<usize>) {
        let bottom = bottom.unwrap_or(self.lines);
        if top >= bottom {
            return;
        }
        let lines = self.lines as i32;
        self.start = (top as i32 - 1).min(lines);
        self.end = (bottom as i32).min(lines);
    }

    fn is_full_screen(&self) -> bool {
        self.start == 0 && self.end == self.lines as i32
    }
}

struct LoopState {
    write_list: VecDeque<Cow<'static, [u8]>>,
    writing: Option<Writing>,
    parser: Processor<StdSyncHandler>,
    filter: ImageFilter,
    protocol: ImageProtocol,
    scroll_region: ScrollRegion,
}

impl Default for LoopState {
    fn default() -> Self {
        Self {
            write_list: VecDeque::new(),
            writing: None,
            parser: Processor::new(),
            filter: ImageFilter::new(),
            protocol: ImageProtocol::new(),
            scroll_region: ScrollRegion::default(),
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

pub(crate) fn spawn<U, P>(
    name: String,
    term: Arc<FairMutex<Term<U>>>,
    event_proxy: U,
    mut pty: P,
    images: Arc<Mutex<ImageStore>>,
    images_enabled: Arc<AtomicBool>,
    cell_metrics: Arc<AtomicU64>,
) -> io::Result<LoopNotifier>
where
    U: EventListener + Clone + Send + 'static,
    P: tty::EventedPty + OnResize + Send + 'static,
{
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
                stop_sync(&mut state, &term, &images, &images_enabled);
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

fn drain_channel<P: tty::EventedPty + OnResize>(
    state: &mut LoopState,
    rx: &mut LoopReceiver,
    pty: &mut P,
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

fn pty_write<P: tty::EventedPty + OnResize>(
    state: &mut LoopState,
    pty: &mut P,
) -> io::Result<()> {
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
fn pty_read<U, P>(
    state: &mut LoopState,
    pty: &mut P,
    term: &Arc<FairMutex<Term<U>>>,
    event_proxy: &U,
    buf: &mut [u8],
    images: &Arc<Mutex<ImageStore>>,
    images_enabled: &Arc<AtomicBool>,
    cell_metrics: &Arc<AtomicU64>,
    notifier: &LoopNotifier,
) -> io::Result<()>
where
    U: EventListener + Clone + Send + 'static,
    P: tty::EventedPty + OnResize,
{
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
        let LoopState {
            parser,
            filter,
            protocol,
            scroll_region,
            ..
        } = &mut *state;
        let term_ref: &mut Term<U> = guard;
        if !enabled {
            // Keep the APC filter state across reads so a Kitty sequence split
            // around a disable/enable boundary cannot leak its payload into the
            // terminal grid. Only protocol transmissions need resetting.
            protocol.reset_pending();
        }
        filter.feed(&buf[..unprocessed], |segment| match segment {
            ImageSegment::Text(bytes) => advance_text(
                parser,
                term_ref,
                images,
                images_enabled,
                scroll_region,
                bytes,
            ),
            ImageSegment::Kitty(payload) => {
                // Disabled graphics are still consumed by the filter, but their
                // payloads never reach the VTE parser or the image protocol.
                if !images_enabled.load(Ordering::Relaxed) {
                    return;
                }
                // Alternate-screen programs do not own the main screen's
                // image store. Reject their graphics so the main screen
                // keeps its images and clients get an explicit error.
                if term_ref
                    .mode()
                    .contains(alacritty_terminal::term::TermMode::ALT_SCREEN)
                {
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
                    apply_cursor_advance_tracked(
                        term_ref,
                        advance,
                        cell_metrics.load(Ordering::Relaxed),
                        images,
                        images_enabled,
                        scroll_region,
                    );
                }
                image_changed |= changed;
            },
        });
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
        if lines >= 0 {
            store.record_scroll(term.grid(), lines);
        } else {
            store.record_scroll_down(term.grid(), -lines);
        }
    }
}

fn stop_sync<U: EventListener>(
    state: &mut LoopState,
    term: &Arc<FairMutex<Term<U>>>,
    images: &Arc<Mutex<ImageStore>>,
    images_enabled: &AtomicBool,
) {
    let LoopState {
        parser,
        scroll_region,
        ..
    } = state;
    let mut guard = term.lock();
    scroll_region.sync(guard.screen_lines(), guard.columns());
    let mut handler = ScrollHandler {
        term: &mut *guard,
        images,
        images_enabled,
        region: scroll_region,
        scrolls: 0,
    };
    parser.stop_sync(&mut handler);
    if !handler.term.mode().contains(TermMode::ALT_SCREEN) {
        handler.flush_scrolls();
        observe_images(handler.images, handler.images_enabled, handler.term);
    }
}

struct ScrollHandler<'a, U: EventListener> {
    term: &'a mut Term<U>,
    images: &'a Arc<Mutex<ImageStore>>,
    images_enabled: &'a AtomicBool,
    region: &'a mut ScrollRegion,
    scrolls: i64,
}

impl<U: EventListener> ScrollHandler<'_, U> {
    fn flush_scrolls(&mut self) {
        if self.scrolls != 0 {
            record_images_scroll(
                self.images,
                self.images_enabled,
                self.term,
                self.scrolls,
            );
            self.scrolls = 0;
        }
    }

    fn linefeed_scrolls(&self) -> bool {
        !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.region.is_full_screen()
            && self.term.grid().cursor.point.line.0 + 1 == self.region.end
    }

    fn input_wrap_scrolls(&self, c: char) -> bool {
        let width = c.width();
        let wraps = width.is_some_and(|width| width > 0)
            && (self.term.grid().cursor.input_needs_wrap
                || (width == Some(2)
                    && self.term.grid().cursor.point.column.0 + 1
                        >= self.term.columns()));
        wraps
            && self.term.mode().contains(TermMode::LINE_WRAP)
            && !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.region.is_full_screen()
            && self.term.grid().cursor.point.line.0 + 1 == self.region.end
    }

    fn full_screen_scrolls(&self, lines: usize) -> i64 {
        if self.term.mode().contains(TermMode::ALT_SCREEN)
            || !self.region.is_full_screen()
        {
            return 0;
        }
        lines.min((self.region.end - self.region.start) as usize) as i64
    }
}

macro_rules! forward_handler {
    ($($name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(
            fn $name(&mut self, $($arg: $ty),*) {
                Handler::$name(self.term, $($arg),*);
            }
        )*
    };
}

impl<U: EventListener> Handler for ScrollHandler<'_, U> {
    fn linefeed(&mut self) {
        if self.linefeed_scrolls() {
            self.scrolls += 1;
        }
        Handler::linefeed(self.term);
    }

    fn newline(&mut self) {
        if self.linefeed_scrolls() {
            self.scrolls += 1;
        }
        Handler::newline(self.term);
    }

    fn input(&mut self, c: char) {
        if self.input_wrap_scrolls(c) {
            self.scrolls += 1;
        }
        Handler::input(self.term, c);
    }

    fn put_tab(&mut self, count: u16) {
        if self.term.grid().cursor.input_needs_wrap && self.linefeed_scrolls() {
            self.scrolls += 1;
        }
        Handler::put_tab(self.term, count);
    }

    fn scroll_up(&mut self, lines: usize) {
        self.scrolls += self.full_screen_scrolls(lines);
        Handler::scroll_up(self.term, lines);
    }

    fn scroll_down(&mut self, lines: usize) {
        self.scrolls -= self.full_screen_scrolls(lines);
        Handler::scroll_down(self.term, lines);
    }

    fn insert_blank_lines(&mut self, lines: usize) {
        if self.term.grid().cursor.point.line.0 == self.region.start {
            self.scrolls -= self.full_screen_scrolls(lines);
        }
        Handler::insert_blank_lines(self.term, lines);
    }

    fn delete_lines(&mut self, lines: usize) {
        if self.term.grid().cursor.point.line.0 == self.region.start {
            self.scrolls += self.full_screen_scrolls(lines);
        }
        Handler::delete_lines(self.term, lines);
    }

    fn reverse_index(&mut self) {
        if self.term.grid().cursor.point.line.0 == self.region.start {
            self.scrolls -= self.full_screen_scrolls(1);
        }
        Handler::reverse_index(self.term);
    }

    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        self.flush_scrolls();
        Handler::set_scrolling_region(self.term, top, bottom);
        self.region.set(top, bottom);
    }

    fn set_private_mode(&mut self, mode: PrivateMode) {
        let entering_alt = matches!(
            mode,
            PrivateMode::Named(NamedPrivateMode::SwapScreenAndSetRestoreCursor)
        ) && !self
            .term
            .mode()
            .contains(TermMode::ALT_SCREEN);
        if entering_alt {
            self.flush_scrolls();
            observe_images(self.images, self.images_enabled, self.term);
        }
        Handler::set_private_mode(self.term, mode);
        if matches!(mode, PrivateMode::Named(NamedPrivateMode::ColumnMode)) {
            self.region.reset();
        }
    }

    fn unset_private_mode(&mut self, mode: PrivateMode) {
        Handler::unset_private_mode(self.term, mode);
        if matches!(mode, PrivateMode::Named(NamedPrivateMode::ColumnMode)) {
            self.region.reset();
        }
    }

    fn reset_state(&mut self) {
        if !self.term.mode().contains(TermMode::ALT_SCREEN) {
            self.flush_scrolls();
        }
        Handler::reset_state(self.term);
        self.region.reset();
        self.scrolls = 0;
    }

    forward_handler! {
        decaln();
        goto(line: i32, column: usize);
        goto_line(line: i32);
        goto_col(column: usize);
        insert_blank(count: usize);
        move_up(lines: usize);
        move_down(lines: usize);
        move_forward(columns: usize);
        move_backward(columns: usize);
        identify_terminal(intermediate: Option<char>);
        report_keyboard_mode();
        push_keyboard_mode(mode: KeyboardModes);
        pop_keyboard_modes(count: u16);
        set_keyboard_mode(
            mode: KeyboardModes,
            behavior: KeyboardModesApplyBehavior
        );
        set_modify_other_keys(mode: ModifyOtherKeys);
        report_modify_other_keys();
        set_scp(char_path: ScpCharPath, update_mode: ScpUpdateMode);
        device_status(arg: usize);
        move_down_and_cr(lines: usize);
        move_up_and_cr(lines: usize);
        backspace();
        carriage_return();
        bell();
        substitute();
        set_horizontal_tabstop();
        erase_chars(count: usize);
        delete_chars(count: usize);
        move_backward_tabs(count: u16);
        move_forward_tabs(count: u16);
        save_cursor_position();
        restore_cursor_position();
        clear_line(mode: LineClearMode);
        clear_screen(mode: ClearMode);
        clear_tabs(mode: TabulationClearMode);
        set_tabs(interval: u16);
        set_hyperlink(link: Option<Hyperlink>);
        set_mouse_cursor_icon(icon: CursorIcon);
        terminal_attribute(attr: Attr);
        set_mode(mode: Mode);
        unset_mode(mode: Mode);
        report_mode(mode: Mode);
        report_private_mode(mode: PrivateMode);
        set_keypad_application_mode();
        unset_keypad_application_mode();
        configure_charset(index: CharsetIndex, charset: StandardCharset);
        set_active_charset(index: CharsetIndex);
        set_color(index: usize, color: Rgb);
        dynamic_color_sequence(
            prefix: String,
            index: usize,
            terminator: &str
        );
        reset_color(index: usize);
        clipboard_store(byte: u8, data: &[u8]);
        clipboard_load(byte: u8, text: &str);
        set_cursor_style(style: Option<CursorStyle>);
        set_cursor_shape(shape: CursorShape);
        set_title(title: Option<String>);
        push_title();
        pop_title();
        text_area_size_pixels();
        text_area_size_chars();
    }
}

pub(crate) fn advance_text<U: EventListener>(
    parser: &mut Processor<StdSyncHandler>,
    term: &mut Term<U>,
    images: &Arc<Mutex<ImageStore>>,
    images_enabled: &AtomicBool,
    scroll_region: &mut ScrollRegion,
    bytes: &[u8],
) {
    scroll_region.sync(term.screen_lines(), term.columns());
    let mut handler = ScrollHandler {
        term,
        images,
        images_enabled,
        region: scroll_region,
        scrolls: 0,
    };
    parser.advance(&mut handler, bytes);
    // Full-screen applications own the alternate screen and must not move
    // the main screen's image scroll offset or placements. Pending
    // main-screen scrolls were flushed before any alternate-screen swap.
    if !handler.term.mode().contains(TermMode::ALT_SCREEN) {
        handler.flush_scrolls();
        observe_images(handler.images, handler.images_enabled, handler.term);
    }
}

/// Applies a Kitty cursor movement once real cell metrics are known. Before
/// the first resize the packed metrics are zero, so the cursor is left alone
/// instead of assuming a 1x1 cell size.
#[cfg(test)]
pub(crate) fn apply_cursor_advance<U: EventListener>(
    term: &mut Term<U>,
    advance: crate::image::CursorAdvance,
    packed_cell_metrics: u64,
) {
    if let Some((columns, rows)) =
        cursor_advance_cells(advance, packed_cell_metrics)
    {
        advance_cursor(term, columns, rows);
    }
}

fn cursor_advance_cells(
    advance: crate::image::CursorAdvance,
    packed_cell_metrics: u64,
) -> Option<(usize, usize)> {
    if advance.cursor_control == Some(1) || packed_cell_metrics == 0 {
        return None;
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
    Some((columns as usize, rows as usize))
}

pub(crate) fn apply_cursor_advance_tracked<U: EventListener>(
    term: &mut Term<U>,
    advance: crate::image::CursorAdvance,
    packed_cell_metrics: u64,
    images: &Arc<Mutex<ImageStore>>,
    images_enabled: &AtomicBool,
    scroll_region: &mut ScrollRegion,
) {
    let Some((columns, rows)) =
        cursor_advance_cells(advance, packed_cell_metrics)
    else {
        return;
    };
    scroll_region.sync(term.screen_lines(), term.columns());
    let mut handler = ScrollHandler {
        term,
        images,
        images_enabled,
        region: scroll_region,
        scrolls: 0,
    };
    let start = handler.term.grid().cursor.point.column.0;
    let screen_columns = handler.term.columns();
    let next_column = start.saturating_add(columns);
    if next_column < screen_columns {
        handler.goto_col(next_column);
    } else {
        handler.carriage_return();
    }
    for _ in 0..rows {
        handler.linefeed();
    }
    if !handler.term.mode().contains(TermMode::ALT_SCREEN) {
        handler.flush_scrolls();
        observe_images(handler.images, handler.images_enabled, handler.term);
    }
}

#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::{test::TermSize, Config, Term};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    fn capped_term() -> Term<VoidListener> {
        let config = Config {
            scrolling_history: 4,
            ..Config::default()
        };
        Term::new(config, &TermSize::new(8, 4), VoidListener)
    }

    fn fill_scrollback<U: EventListener>(
        parser: &mut Processor<StdSyncHandler>,
        term: &mut Term<U>,
        images: &Arc<Mutex<ImageStore>>,
        enabled: &AtomicBool,
        region: &mut ScrollRegion,
    ) {
        advance_text(
            parser,
            term,
            images,
            enabled,
            region,
            b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\n",
        );
    }

    fn place_bottom_image<U: EventListener>(
        term: &Term<U>,
        store: &mut ImageStore,
    ) {
        let offset = store.observe_grid(term.grid());
        let cursor = term.grid().cursor.point;
        assert!(ImageProtocol::new().handle(
            b"a=T,f=32,t=d,i=7,s=1,v=1;/////w==",
            ImageAnchor {
                line: (offset + i64::from(cursor.line.0)) as i32,
                column: cursor.column.0,
            },
            store,
            |_| {},
        ));
    }

    #[test]
    fn next_line_is_forwarded_when_images_are_disabled() {
        let mut term = capped_term();
        let mut parser = Processor::<StdSyncHandler>::new();
        let images = Arc::new(Mutex::new(ImageStore::new()));
        let enabled = AtomicBool::new(false);
        let mut region = ScrollRegion::default();
        advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1b[1;1H\x1bE",
        );
        assert_eq!(term.grid().cursor.point.line.0, 1);
    }

    #[test]
    fn next_line_scrolls_image_anchors_with_capped_scrollback() {
        let mut term = capped_term();
        let mut parser = Processor::<StdSyncHandler>::new();
        let images = Arc::new(Mutex::new(ImageStore::new()));
        let enabled = AtomicBool::new(true);
        let mut region = ScrollRegion::default();
        fill_scrollback(&mut parser, &mut term, &images, &enabled, &mut region);
        parser.advance(&mut term, b"\x1b[4;8H");
        {
            let mut store = images.lock().unwrap();
            place_bottom_image(&term, &mut store);
        }
        let initial_offset = images.lock().unwrap().observe_grid(term.grid());
        advance_text(
            &mut parser,
            &mut term,
            &images,
            &enabled,
            &mut region,
            b"\x1bE",
        );
        assert_eq!(term.grid().history_size(), 4);
        let mut store = images.lock().unwrap();
        let offset = store.observe_grid(term.grid());
        assert_eq!(offset, initial_offset + 1);
        assert_eq!(store.renderables(offset, 10, 10)[0].line, 2);
    }

    #[test]
    fn synchronized_update_flush_counts_bottom_row_wrap() {
        let mut term = capped_term();
        let mut parser = Processor::<StdSyncHandler>::new();
        let store = ImageStore::new();
        let images = Arc::new(Mutex::new(store));
        let enabled = AtomicBool::new(true);
        let mut region = ScrollRegion::default();
        fill_scrollback(&mut parser, &mut term, &images, &enabled, &mut region);
        parser.advance(&mut term, b"\x1b[4;8H");
        {
            let mut store = images.lock().unwrap();
            place_bottom_image(&term, &mut store);
        }
        let initial_offset = images.lock().unwrap().observe_grid(term.grid());
        let term = Arc::new(FairMutex::new(term));
        let mut state = LoopState::default();
        {
            let mut guard = term.lock();
            advance_text(
                &mut state.parser,
                &mut *guard,
                &images,
                &enabled,
                &mut region,
                b"\x1b[?2026h",
            );
            advance_text(
                &mut state.parser,
                &mut *guard,
                &images,
                &enabled,
                &mut region,
                b"ab",
            );
        }
        stop_sync(&mut state, &term, &images, &enabled);
        let guard = term.lock();
        assert_eq!(guard.grid().history_size(), 4);
        assert_eq!(guard.grid().cursor.point.column.0, 1);
        let mut store = images.lock().unwrap();
        let offset = store.observe_grid(guard.grid());
        assert_eq!(offset, initial_offset + 1);
        assert_eq!(store.renderables(offset, 10, 10)[0].line, 2);
    }

    #[test]
    fn kitty_cursor_advance_counts_linefeed_scrolls() {
        let mut term = capped_term();
        let mut parser = Processor::<StdSyncHandler>::new();
        let store = ImageStore::new();
        let images = Arc::new(Mutex::new(store));
        let enabled = AtomicBool::new(true);
        let mut region = ScrollRegion::default();
        fill_scrollback(&mut parser, &mut term, &images, &enabled, &mut region);
        parser.advance(&mut term, b"\x1b[4;1H");
        {
            let mut store = images.lock().unwrap();
            place_bottom_image(&term, &mut store);
        }
        let initial_offset = images.lock().unwrap().observe_grid(term.grid());
        apply_cursor_advance_tracked(
            &mut term,
            crate::image::CursorAdvance {
                columns: Some(1),
                rows: Some(5),
                image_width: 0,
                image_height: 0,
                cursor_control: None,
            },
            1,
            &images,
            &enabled,
            &mut region,
        );
        assert_eq!(term.grid().history_size(), 4);
        let mut store = images.lock().unwrap();
        let offset = store.observe_grid(term.grid());
        assert_eq!(offset, initial_offset + 5);
        assert_eq!(store.renderables(offset, 10, 10)[0].line, -2);
    }
}
