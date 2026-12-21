pub mod settings;

use crate::image::{ImageStore, RenderableImage};
use crate::pty_loop::{self, LoopMsg, LoopNotifier};
use crate::types::Size;
use alacritty_terminal::event::{
    Event, EventListener, Notify, OnResize, WindowSize,
};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{
    Selection, SelectionRange, SelectionType as AlacrittySelectionType,
};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::{
    self, cell::Cell, cell::Flags, test::TermSize, viewport_to_point, Term, TermMode,
};
use alacritty_terminal::{tty, Grid};
use egui::Modifiers;
use settings::BackendSettings;
use std::borrow::Cow;
use std::cmp::min;
use std::collections::BTreeMap;
use std::io::{Read, Result, Write};
use std::ops::{Index, RangeInclusive};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{mpsc, Arc, Mutex};

/// Number of scrollback lines scanned while holding the terminal lock. The
/// worker releases the lock between chunks so rendering can interleave.
const SEARCH_CHUNK_LINES: i32 = 512;

pub type TerminalMode = TermMode;
pub type PtyEvent = Event;
pub type SelectionType = AlacrittySelectionType;
pub type OutputSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

#[derive(Debug, Clone)]
pub enum BackendCommand {
    Write(Vec<u8>),
    Scroll(i32),
    Resize(Size, Size),
    SelectStart(SelectionType, f32, f32),
    SelectUpdate(f32, f32),
    ProcessLink(LinkAction, Point),
    MouseReport(MouseButton, Modifiers, Point, bool),
}

/// One scrollback match. `start`/`end` are inclusive terminal grid points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub start: Point,
    pub end: Point,
}

/// Snapshot result for a scrollback search. `total_lines` includes visible and
/// scrollback lines so the host can place matches on a minimap.
#[derive(Clone, Debug, Default)]
pub struct SearchResult {
    pub matches: Vec<SearchMatch>,
    pub total_lines: usize,
    pub screen_lines: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub enum MouseMode {
    Sgr,
    Normal(bool),
}

impl From<TermMode> for MouseMode {
    fn from(term_mode: TermMode) -> Self {
        if term_mode.contains(TermMode::SGR_MOUSE) {
            MouseMode::Sgr
        } else if term_mode.contains(TermMode::UTF8_MOUSE) {
            MouseMode::Normal(true)
        } else {
            MouseMode::Normal(false)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum MouseButton {
    LeftButton = 0,
    MiddleButton = 1,
    RightButton = 2,
    LeftMove = 32,
    MiddleMove = 33,
    RightMove = 34,
    NoneMove = 35,
    ScrollUp = 64,
    ScrollDown = 65,
    Other = 99,
}

#[derive(Debug, Clone)]
pub enum LinkAction {
    Clear,
    Hover,
    Open,
}

#[derive(Clone, Copy, Debug)]
pub struct TerminalSize {
    pub cell_width: u16,
    pub cell_height: u16,
    num_cols: u16,
    num_lines: u16,
    layout_size: Size,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self {
            cell_width: 1,
            cell_height: 1,
            num_cols: 80,
            num_lines: 50,
            layout_size: Size::default(),
        }
    }
}

impl Dimensions for TerminalSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.num_lines as usize
    }

    fn columns(&self) -> usize {
        self.num_cols as usize
    }

    fn last_column(&self) -> Column {
        Column(self.num_cols as usize - 1)
    }

    fn bottommost_line(&self) -> Line {
        Line(self.num_lines as i32 - 1)
    }
}

impl From<TerminalSize> for WindowSize {
    fn from(size: TerminalSize) -> Self {
        Self {
            num_lines: size.num_lines,
            num_cols: size.num_cols,
            cell_width: size.cell_width,
            cell_height: size.cell_height,
        }
    }
}

pub struct TerminalBackend {
    pub id: u64,
    pub url_regex: RegexSearch,
    term: Arc<FairMutex<Term<EventProxy>>>,
    size: TerminalSize,
    notifier: LoopNotifier,
    images: Arc<Mutex<ImageStore>>,
    images_enabled: Arc<AtomicBool>,
    cell_metrics: Arc<AtomicU64>,
    last_content: RenderableContent,
    output_tap: OutputTap,
}

impl TerminalBackend {
    pub fn new(
        id: u64,
        app_context: egui::Context,
        pty_event_proxy_sender: Sender<(u64, PtyEvent)>,
        settings: BackendSettings,
    ) -> Result<Self> {
        let pty_config = tty::Options {
            shell: Some(tty::Shell::new(settings.shell, settings.args)),
            working_directory: settings.working_directory,
            env: settings.env,
            ..tty::Options::default()
        };
        let config = term::Config::default();
        let terminal_size = TerminalSize::default();
        let pty = tty::new(&pty_config, terminal_size.into(), id)?;
        let output_tap = OutputTap::default();
        let tapped_pty = TappedPty::new(pty, output_tap.clone());
        let (event_sender, event_receiver) = mpsc::channel();
        let event_proxy = EventProxy(event_sender);
        let mut term = Term::new(config, &terminal_size, event_proxy.clone());
        let initial_content = RenderableContent {
            grid: term.grid().clone(),
            selectable_range: None,
            terminal_mode: *term.mode(),
            terminal_size,
            cursor: term.grid_mut().cursor_cell().clone(),
            hovered_hyperlink: None,
            images: Vec::new(),
        };
        let term = Arc::new(FairMutex::new(term));
        let images = Arc::new(Mutex::new(ImageStore::new()));
        let images_enabled = Arc::new(AtomicBool::new(settings.images_enabled));
        let cell_metrics = Arc::new(AtomicU64::new(0));
        let notifier = pty_loop::spawn(
            format!("pty_event_loop_{id}"),
            term.clone(),
            event_proxy,
            tapped_pty,
            images.clone(),
            images_enabled.clone(),
            cell_metrics.clone(),
        )?;
        let url_regex = RegexSearch::new(r#"(ipfs:|ipns:|magnet:|mailto:|gemini://|gopher://|https://|http://|news:|file://|git://|ssh:|ftp://)[^\u{0000}-\u{001F}\u{007F}-\u{009F}<>"\s{-}\^⟨⟩`]+"#).unwrap();
        let _pty_event_subscription = std::thread::Builder::new()
            .name(format!("pty_event_subscription_{}", id))
            .spawn(move || loop {
                if let Ok(event) = event_receiver.recv() {
                    pty_event_proxy_sender
                        .send((id, event.clone()))
                        .unwrap_or_else(|_| {
                            panic!("pty_event_subscription_{}: sending PtyEvent is failed", id)
                        });
                    app_context.clone().request_repaint();
                    if let Event::Exit = event {
                        break;
                    }
                }
            })?;

        Ok(Self {
            id,
            url_regex,
            term: term.clone(),
            size: terminal_size,
            notifier,
            images,
            images_enabled,
            cell_metrics,
            last_content: initial_content,
            output_tap,
        })
    }

    /// Receives a copy of every raw byte read from the PTY. The sink runs on
    /// the PTY reader thread, so it should hand data off without blocking.
    pub fn set_output_sink(&self, sink: Option<OutputSink>) {
        self.output_tap.set_sink(sink);
    }

    /// Adds a raw-PTY-output listener that coexists with recording.
    pub fn subscribe_output_sink(&self, sink: OutputSink) -> u64 {
        self.output_tap.subscribe_sink(sink)
    }

    /// Removes a listener returned by [`Self::subscribe_output_sink`].
    pub fn unsubscribe_output_sink(&self, id: u64) {
        self.output_tap.unsubscribe_sink(id);
    }

    /// Current terminal grid size as `(columns, rows)`.
    pub fn terminal_size(&self) -> (u16, u16) {
        (self.size.num_cols, self.size.num_lines)
    }

    pub fn process_command(&mut self, cmd: BackendCommand) {
        let term = self.term.clone();
        let mut term = term.lock();
        match cmd {
            BackendCommand::Write(input) => {
                self.write(input);
                term.scroll_display(Scroll::Bottom);
            },
            BackendCommand::Scroll(delta) => {
                self.scroll(&mut term, delta);
            },
            BackendCommand::Resize(layout_size, font_size) => {
                self.resize(&mut term, layout_size, font_size);
            },
            BackendCommand::SelectStart(selection_type, x, y) => {
                self.start_selection(&mut term, selection_type, x, y);
            },
            BackendCommand::SelectUpdate(x, y) => {
                self.update_selection(&mut term, x, y);
            },
            BackendCommand::ProcessLink(link_action, point) => {
                self.process_link_action(&term, link_action, point);
            },
            BackendCommand::MouseReport(button, modifiers, point, pressed) => {
                self.process_mouse_report(button, modifiers, point, pressed);
            },
        };
    }

    pub fn selection_point(
        x: f32,
        y: f32,
        terminal_size: &TerminalSize,
        display_offset: usize,
    ) -> Point {
        let col = (x as usize) / (terminal_size.cell_width as usize);
        let col = min(Column(col), Column(terminal_size.num_cols as usize - 1));

        let line = (y as usize) / (terminal_size.cell_height as usize);
        let line = min(line, terminal_size.num_lines as usize - 1);

        viewport_to_point(display_offset, Point::new(line, col))
    }

    pub fn selectable_content(&self) -> String {
        // repterm: clipboard and context reads must use the live grid and
        // selection. `last_content` is refreshed by the next render pass, so a
        // release or copy handled before that pass would otherwise read a stale
        // (often empty) selection, including on the alternate screen.
        let terminal = self.term.lock();
        selection_text(&terminal)
    }

    pub fn sync(&mut self) -> &RenderableContent {
        let term = self.term.clone();
        let mut terminal = term.lock();
        let selectable_range = match &terminal.selection {
            Some(s) => s.to_range(&terminal),
            None => None,
        };

        let cursor = terminal.grid_mut().cursor_cell().clone();
        self.last_content.grid = terminal.grid().clone();
        self.last_content.selectable_range = selectable_range;
        self.last_content.cursor = cursor.clone();
        self.last_content.terminal_mode = *terminal.mode();
        self.last_content.terminal_size = self.size;
        let images_visible = self.images_enabled.load(Ordering::Relaxed)
            && !terminal.mode().contains(TermMode::ALT_SCREEN);
        self.last_content.images = if images_visible {
            match self.images.lock() {
                Ok(mut store) => {
                    let scroll_offset = store.observe_grid(terminal.grid());
                    store.renderables(
                        scroll_offset,
                        self.size.cell_width,
                        self.size.cell_height,
                    )
                },
                Err(poisoned) => {
                    let mut store = poisoned.into_inner();
                    let scroll_offset = store.observe_grid(terminal.grid());
                    store.renderables(
                        scroll_offset,
                        self.size.cell_width,
                        self.size.cell_height,
                    )
                },
            }
        } else {
            Vec::new()
        };
        self.last_content()
    }

    /// Enables or disables opt-in Kitty graphics protocol handling. Disabling
    /// it also drops any decoded image data held by this pane.
    pub fn set_images_enabled(&mut self, enabled: bool) {
        let previous = self.images_enabled.swap(enabled, Ordering::Relaxed);
        if previous && !enabled {
            match self.images.lock() {
                Ok(mut store) => store.clear(),
                Err(poisoned) => poisoned.into_inner().clear(),
            }
            self.last_content.images.clear();
        }
    }

    pub fn last_content(&self) -> &RenderableContent {
        &self.last_content
    }

    /// Writes bytes into the terminal display without sending them to the shell.
    pub fn inject_output(&mut self, bytes: &[u8]) {
        let term = self.term.clone();
        let mut term = term.lock();
        let mut parser =
            alacritty_terminal::vte::ansi::Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        parser.advance(&mut *term, bytes);
        term.scroll_display(Scroll::Bottom);
    }

    /// Writes output ending in CRLF and restores the current prompt's cell attributes.
    pub fn inject_output_preserving_prompt(&mut self, bytes: &[u8]) {
        let term = self.term.clone();
        let mut term = term.lock();
        inject_output_preserving_prompt(&mut term, bytes);
    }

    /// Searches the full scrollback and visible screen. `max_matches` caps the
    /// result, and the scan releases the terminal lock between line chunks so
    /// large buffers do not block rendering for the whole search. Callers
    /// debounce query changes.
    pub fn search(
        &self,
        query: &str,
        use_regex: bool,
        case_sensitive: bool,
        whole_word: bool,
        max_matches: usize,
    ) -> std::result::Result<SearchResult, String> {
        search_query(
            &self.term,
            query,
            use_regex,
            case_sensitive,
            whole_word,
            max_matches,
            None,
        )
    }

    /// Runs [`Self::search`] on a worker thread. The scan is split into line
    /// chunks and the terminal lock is released between them, so rendering can
    /// interleave; setting `cancel` stops the worker early. `done` receives the
    /// result after the final lock is released.
    pub fn search_async<F>(
        &self,
        query: String,
        use_regex: bool,
        case_sensitive: bool,
        whole_word: bool,
        max_matches: usize,
        cancel: Arc<AtomicBool>,
        done: F,
    ) -> std::io::Result<()>
    where
        F: FnOnce(std::result::Result<SearchResult, String>) + Send + 'static,
    {
        let term = self.term.clone();
        std::thread::Builder::new()
            .name("repterm-search".to_owned())
            .spawn(move || {
                let result = search_query(
                    &term,
                    &query,
                    use_regex,
                    case_sensitive,
                    whole_word,
                    max_matches,
                    Some(&cancel),
                );
                done(result);
            })?;
        Ok(())
    }

    /// Scrolls `line` into view, centering it when it is outside the viewport,
    /// without writing anything to the PTY.
    pub fn scroll_to_line(&mut self, line: i32) {
        let mut term = self.term.lock();
        scroll_term_to_line(&mut term, line);
    }

    fn process_link_action(
        &mut self,
        terminal: &Term<EventProxy>,
        link_action: LinkAction,
        point: Point,
    ) {
        match link_action {
            LinkAction::Hover => {
                self.last_content.hovered_hyperlink = self.regex_match_at(
                    terminal,
                    point,
                    &mut self.url_regex.clone(),
                );
            },
            LinkAction::Clear => {
                self.last_content.hovered_hyperlink = None;
            },
            LinkAction::Open => {
                self.open_link();
            },
        };
    }

    fn open_link(&self) {
        if let Some(range) = &self.last_content.hovered_hyperlink {
            let start = range.start();
            let end = range.end();

            let mut url = String::from(self.last_content.grid.index(*start).c);
            for indexed in self.last_content.grid.iter_from(*start) {
                url.push(indexed.c);
                if indexed.point == *end {
                    break;
                }
            }

            open::that(url).unwrap_or_else(|_| {
                panic!("link opening is failed");
            })
        }
    }

    fn process_mouse_report(
        &self,
        button: MouseButton,
        modifiers: Modifiers,
        point: Point,
        pressed: bool,
    ) {
        let mut mods = 0;
        if modifiers.contains(Modifiers::SHIFT) {
            mods += 4;
        }
        if modifiers.contains(Modifiers::ALT) {
            mods += 8;
        }
        if modifiers.contains(Modifiers::COMMAND) {
            mods += 16;
        }

        match MouseMode::from(self.last_content().terminal_mode) {
            MouseMode::Sgr => {
                self.sgr_mouse_report(point, button as u8 + mods, pressed)
            },
            MouseMode::Normal(is_utf8) => {
                if pressed {
                    self.normal_mouse_report(
                        point,
                        button as u8 + mods,
                        is_utf8,
                    )
                } else {
                    self.normal_mouse_report(point, 3 + mods, is_utf8)
                }
            },
        }
    }

    fn sgr_mouse_report(&self, point: Point, button: u8, pressed: bool) {
        let c = if pressed { 'M' } else { 'm' };

        let msg = format!(
            "\x1b[<{};{};{}{}",
            button,
            point.column + 1,
            point.line + 1,
            c
        );

        self.notifier.notify(msg.as_bytes().to_vec());
    }

    fn normal_mouse_report(&self, point: Point, button: u8, is_utf8: bool) {
        let Point { line, column } = point;
        let max_point = if is_utf8 { 2015 } else { 223 };

        if line >= max_point || column >= max_point {
            return;
        }

        let mut msg = vec![b'\x1b', b'[', b'M', 32 + button];

        let mouse_pos_encode = |pos: usize| -> Vec<u8> {
            let pos = 32 + 1 + pos;
            let first = 0xC0 + pos / 64;
            let second = 0x80 + (pos & 63);
            vec![first as u8, second as u8]
        };

        if is_utf8 && column >= Column(95) {
            msg.append(&mut mouse_pos_encode(column.0));
        } else {
            msg.push(32 + 1 + column.0 as u8);
        }

        if is_utf8 && line >= 95 {
            msg.append(&mut mouse_pos_encode(line.0 as usize));
        } else {
            msg.push(32 + 1 + line.0 as u8);
        }

        self.notifier.notify(msg);
    }

    fn start_selection(
        &mut self,
        terminal: &mut Term<EventProxy>,
        selection_type: SelectionType,
        x: f32,
        y: f32,
    ) {
        let location = Self::selection_point(
            x,
            y,
            &self.size,
            terminal.grid().display_offset(),
        );
        terminal.selection = Some(Selection::new(
            selection_type,
            location,
            self.selection_side(x),
        ));
    }

    fn update_selection(
        &mut self,
        terminal: &mut Term<EventProxy>,
        x: f32,
        y: f32,
    ) {
        let display_offset = terminal.grid().display_offset();
        if let Some(ref mut selection) = terminal.selection {
            let location =
                Self::selection_point(x, y, &self.size, display_offset);
            selection.update(location, self.selection_side(x));
        }
    }

    fn selection_side(&self, x: f32) -> Side {
        let cell_x = x as usize % self.size.cell_width as usize;
        let half_cell_width = (self.size.cell_width as f32 / 2.0) as usize;

        if cell_x > half_cell_width {
            Side::Right
        } else {
            Side::Left
        }
    }

    fn resize(
        &mut self,
        terminal: &mut Term<EventProxy>,
        layout_size: Size,
        font_size: Size,
    ) {
        if layout_size == self.size.layout_size
            && font_size.width as u16 == self.size.cell_width
            && font_size.height as u16 == self.size.cell_height
        {
            return;
        }

        let lines = (layout_size.height / font_size.height.floor()) as u16;
        let cols = (layout_size.width / font_size.width.floor()) as u16;
        if lines > 0 && cols > 0 {
            self.size = TerminalSize {
                layout_size,
                cell_height: font_size.height as u16,
                cell_width: font_size.width as u16,
                num_lines: lines,
                num_cols: cols,
            };

            self.cell_metrics.store(
                ((self.size.cell_width as u64) << 32) | self.size.cell_height as u64,
                Ordering::Relaxed,
            );
            self.notifier.on_resize(self.size.into());
            terminal.resize(TermSize::new(
                self.size.num_cols as usize,
                self.size.num_lines as usize,
            ));
        }
    }

    fn write<I: Into<Cow<'static, [u8]>>>(&self, input: I) {
        self.notifier.notify(input);
    }

    fn scroll(&mut self, terminal: &mut Term<EventProxy>, delta_value: i32) {
        if delta_value != 0 {
            let scroll = Scroll::Delta(delta_value);
            if terminal
                .mode()
                .contains(TermMode::ALTERNATE_SCROLL | TermMode::ALT_SCREEN)
            {
                let line_cmd = if delta_value > 0 { b'A' } else { b'B' };
                let mut content = vec![];

                for _ in 0..delta_value.abs() {
                    content.push(0x1b);
                    content.push(b'O');
                    content.push(line_cmd);
                }

                self.notifier.notify(content);
            } else {
                terminal.grid_mut().scroll_display(scroll);
            }
        }
    }

    /// Based on alacritty/src/display/hint.rs > regex_match_at
    /// Retrieve the match, if the specified point is inside the content matching the regex.
    fn regex_match_at(
        &self,
        terminal: &Term<EventProxy>,
        point: Point,
        regex: &mut RegexSearch,
    ) -> Option<Match> {
        let x = visible_regex_match_iter(terminal, regex)
            .find(|rm| rm.contains(&point));
        x
    }
}

fn search_pattern(
    query: &str,
    use_regex: bool,
    case_sensitive: bool,
    whole_word: bool,
) -> String {
    let mut pattern = String::new();
    pattern.push_str(if case_sensitive { "(?-i)" } else { "(?i)" });
    if whole_word && !use_regex {
        // Alacritty's lazy DFAs reject Unicode word boundaries. ASCII
        // boundaries cover identifiers, paths and compiler output in the
        // terminal while keeping the search engine available. Only add a
        // boundary on an edge that actually ends in a word character;
        // otherwise queries such as `error[E1]`, `#include` or `--flag`
        // could never satisfy the boundary.
        if query.chars().next().is_some_and(is_word_char) {
            pattern.push_str(r"(?-u:\b)");
        }
        pattern.push_str("(?:");
    }
    if use_regex {
        pattern.push_str(query);
    } else {
        pattern.push_str(&escape_regex(query));
    }
    if whole_word && !use_regex {
        pattern.push(')');
        if query.chars().last().is_some_and(is_word_char) {
            pattern.push_str(r"(?-u:\b)");
        }
    }
    pattern
}

fn is_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn escape_regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(
            ch,
            '\\' | '^' | '$' | '.' | '|' | '?' | '*' | '+' | '(' | ')' | '[' | ']' | '{' | '}'
        ) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// Centers `line` in the viewport when it is not already visible. Also used by
/// the headless scroll tests.
fn scroll_term_to_line<T>(term: &mut Term<T>, line: i32) {
    let screen = term.screen_lines() as i32;
    let history = term.history_size() as i32;
    let top = -(history);
    let line = line.clamp(top, screen - 1);
    let current = term.grid().display_offset() as i32;
    let viewport_top = -current;
    let viewport_bottom = viewport_top + screen - 1;
    if line >= viewport_top && line <= viewport_bottom {
        return;
    }
    let desired = (screen / 2 - line).clamp(0, history);
    if desired != current {
        term.grid_mut()
            .scroll_display(Scroll::Delta(desired - current));
    }
}

fn search_query<T>(
    term: &FairMutex<Term<T>>,
    query: &str,
    use_regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    max_matches: usize,
    cancel: Option<&AtomicBool>,
) -> std::result::Result<SearchResult, String> {
    if query.is_empty() {
        let term = term.lock();
        return Ok(SearchResult {
            matches: Vec::new(),
            total_lines: term.total_lines(),
            screen_lines: term.screen_lines(),
            truncated: false,
        });
    }
    let pattern = search_pattern(query, use_regex, case_sensitive, whole_word);
    search_term_chunked(term, &pattern, max_matches, cancel)
}

/// Headless search entry point for the repository-level tests in
/// `tests/search.rs`. Not part of the supported public API.
#[doc(hidden)]
pub fn search_term_for_tests<T>(
    term: &FairMutex<Term<T>>,
    query: &str,
    use_regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    max_matches: usize,
    cancel: Option<&AtomicBool>,
) -> std::result::Result<SearchResult, String> {
    search_query(
        term,
        query,
        use_regex,
        case_sensitive,
        whole_word,
        max_matches,
        cancel,
    )
}

/// Headless scroll entry point for the repository-level tests in
/// `tests/search.rs`. Not part of the supported public API.
#[doc(hidden)]
pub fn scroll_to_line_for_tests<T>(term: &mut Term<T>, line: i32) {
    scroll_term_to_line(term, line);
}

/// Chunked variant used by [`TerminalBackend::search`]. Chunk boundaries are
/// moved to hard line breaks so a match cannot span two chunks, and the lock is
/// dropped between chunks so the render thread can run.
fn search_term_chunked<T>(
    term: &FairMutex<Term<T>>,
    pattern: &str,
    max_matches: usize,
    cancel: Option<&AtomicBool>,
) -> std::result::Result<SearchResult, String> {
    let mut regex = RegexSearch::new(pattern).map_err(|err| err.to_string())?;
    let (mut next_line, bottom, total_lines, screen_lines) = {
        let term = term.lock();
        (
            term.topmost_line().0,
            term.bottommost_line().0,
            term.total_lines(),
            term.screen_lines(),
        )
    };
    let mut matches = Vec::new();
    let mut truncated = false;
    while next_line <= bottom {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
            truncated = true;
            break;
        }
        let term = term.lock();
        let last_column = term.last_column();
        let mut chunk_end = (next_line + SEARCH_CHUNK_LINES - 1).min(bottom);
        while chunk_end < bottom
            && term.grid()[Line(chunk_end)][last_column]
                .flags
                .contains(Flags::WRAPLINE)
        {
            chunk_end += 1;
        }
        let start = Point::new(Line(next_line), Column(0));
        let end = Point::new(Line(chunk_end), last_column);
        for found in RegexIter::new(start, end, Direction::Right, &term, &mut regex) {
            if matches.len() >= max_matches {
                truncated = true;
                break;
            }
            matches.push(SearchMatch {
                start: *found.start(),
                end: *found.end(),
            });
        }
        drop(term);
        if truncated {
            break;
        }
        next_line = chunk_end + 1;
    }
    Ok(SearchResult {
        matches,
        total_lines,
        screen_lines,
        truncated,
    })
}

fn inject_output_preserving_prompt<T: EventListener>(term: &mut Term<T>, bytes: &[u8]) {
    let grid = term.grid();
    let cursor = grid.cursor.clone();
    let width = cursor.point.column.0 + usize::from(cursor.input_needs_wrap);
    let prompt: Vec<Cell> = (0..width)
        .map(|column| grid[Point::new(cursor.point.line, Column(column))].clone())
        .collect();

    let mut parser =
        alacritty_terminal::vte::ansi::Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
    parser.advance(term, bytes);
    let grid = term.grid_mut();
    let line = grid.cursor.point.line;
    for (column, cell) in prompt.into_iter().enumerate() {
        grid[Point::new(line, Column(column))] = cell;
    }
    grid.cursor = cursor;
    grid.cursor.point.line = line;
    // TerminalView::show syncs and paints the full grid on each draw.
    term.scroll_display(Scroll::Bottom);
}

/// Copied from alacritty/src/display/hint.rs:
/// Iterate over all visible regex matches.
fn visible_regex_match_iter<'a>(
    term: &'a Term<EventProxy>,
    regex: &'a mut RegexSearch,
) -> impl Iterator<Item = Match> + 'a {
    let viewport_start = Line(-(term.grid().display_offset() as i32));
    let viewport_end = viewport_start + term.bottommost_line();
    let mut start =
        term.line_search_left(Point::new(viewport_start, Column(0)));
    let mut end = term.line_search_right(Point::new(viewport_end, Column(0)));
    start.line = start.line.max(viewport_start - 100);
    end.line = end.line.min(viewport_end + 100);

    RegexIter::new(start, end, Direction::Right, term, regex)
        .skip_while(move |rm| rm.end().line < viewport_start)
        .take_while(move |rm| rm.start().line <= viewport_end)
}

pub struct RenderableContent {
    pub grid: Grid<Cell>,
    pub hovered_hyperlink: Option<RangeInclusive<Point>>,
    pub selectable_range: Option<SelectionRange>,
    pub cursor: Cell,
    pub terminal_mode: TermMode,
    pub terminal_size: TerminalSize,
    /// Decoded, positioned images for the current viewport. Empty unless the
    /// host opted in to Kitty graphics support.
    pub images: Vec<RenderableImage>,
}

impl Default for RenderableContent {
    fn default() -> Self {
        Self {
            grid: Grid::new(0, 0, 0),
            hovered_hyperlink: None,
            selectable_range: None,
            cursor: Cell::default(),
            terminal_mode: TermMode::empty(),
            terminal_size: TerminalSize::default(),
            images: Vec::new(),
        }
    }
}

impl Drop for TerminalBackend {
    fn drop(&mut self) {
        let _ = self.notifier.send(LoopMsg::Shutdown);
    }
}

/// Optional copies of raw PTY output for repterm's asciicast recorder and
/// agent exec capture. The tap is idle (one atomic load per read) unless at
/// least one listener is active.
#[derive(Clone, Default)]
struct OutputTap {
    inner: Arc<OutputTapInner>,
}

struct OutputTapInner {
    sinks: Mutex<BTreeMap<u64, OutputSink>>,
    next_id: AtomicU64,
    active: AtomicBool,
}

impl Default for OutputTapInner {
    fn default() -> Self {
        Self {
            sinks: Mutex::new(BTreeMap::new()),
            next_id: AtomicU64::new(1),
            active: AtomicBool::new(false),
        }
    }
}

impl OutputTap {
    fn set_sink(&self, sink: Option<OutputSink>) {
        let mut guard = self
            .inner
            .sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match sink {
            Some(sink) => {
                guard.insert(0, sink);
            }
            None => {
                guard.remove(&0);
            }
        }
        self.inner
            .active
            .store(!guard.is_empty(), Ordering::Release);
    }

    fn subscribe_sink(&self, sink: OutputSink) -> u64 {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let mut guard = self
            .inner
            .sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(id, sink);
        self.inner.active.store(true, Ordering::Release);
        id
    }

    fn unsubscribe_sink(&self, id: u64) {
        if id == 0 {
            return;
        }
        let mut guard = self
            .inner
            .sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&id);
        self.inner
            .active
            .store(!guard.is_empty(), Ordering::Release);
    }

    fn push(&self, bytes: &[u8]) {
        if !self.inner.active.load(Ordering::Acquire) {
            return;
        }
        let sinks = {
            let guard = self
                .inner
                .sinks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.values().cloned().collect::<Vec<_>>()
        };
        for sink in sinks {
            sink(bytes);
        }
    }
}

fn selection_text<T: EventListener>(terminal: &Term<T>) -> String {
    let Some(range) = terminal
        .selection
        .as_ref()
        .and_then(|selection| selection.to_range(terminal))
    else {
        return String::new();
    };
    let mut result = String::new();
    for indexed in terminal.grid().display_iter() {
        if range.contains(indexed.point) {
            result.push(indexed.c);
        }
    }
    result
}

#[cfg(test)]
mod output_tap_tests {
    use super::OutputTap;
    use std::sync::{Arc, Mutex};

    #[test]
    fn subscription_coexists_with_recording_sink_and_unsubscribes() {
        let tap = OutputTap::default();
        let primary = Arc::new(Mutex::new(Vec::new()));
        let primary_bytes = Arc::clone(&primary);
        tap.set_sink(Some(Arc::new(move |bytes: &[u8]| {
            primary_bytes.lock().unwrap().extend_from_slice(bytes);
        })));

        let subscription = Arc::new(Mutex::new(Vec::new()));
        let subscription_bytes = Arc::clone(&subscription);
        let id = tap.subscribe_sink(Arc::new(move |bytes: &[u8]| {
            subscription_bytes.lock().unwrap().extend_from_slice(bytes);
        }));
        assert_ne!(id, 0);
        tap.push(b"one");
        assert_eq!(&*primary.lock().unwrap(), b"one");
        assert_eq!(&*subscription.lock().unwrap(), b"one");

        tap.unsubscribe_sink(id);
        tap.push(b"two");
        assert_eq!(&*primary.lock().unwrap(), b"onetwo");
        assert_eq!(&*subscription.lock().unwrap(), b"one");

        tap.set_sink(None);
        tap.push(b"three");
        assert_eq!(&*primary.lock().unwrap(), b"onetwo");
    }
}

/// Wraps an alacritty PTY so reads are observed before the terminal parser sees
/// them. The wrapper delegates polling, writes and child events to the
/// underlying PTY through a shared mutex instead of storing a self-referential
/// pointer.
struct TappedPty<P: tty::EventedReadWrite> {
    inner: Arc<Mutex<P>>,
    reader: TappedReader<P>,
    writer: TappedWriter<P>,
}

impl<P: tty::EventedReadWrite> TappedPty<P> {
    fn new(inner: P, tap: OutputTap) -> Self {
        let inner = Arc::new(Mutex::new(inner));
        Self {
            reader: TappedReader {
                inner: inner.clone(),
                tap,
            },
            writer: TappedWriter {
                inner: inner.clone(),
            },
            inner,
        }
    }
}

struct TappedReader<P: tty::EventedReadWrite> {
    inner: Arc<Mutex<P>>,
    tap: OutputTap,
}

impl<P: tty::EventedReadWrite> Read for TappedReader<P> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("PTY reader lock poisoned"))?;
        let read = inner.reader().read(buf)?;
        if read > 0 {
            self.tap.push(&buf[..read]);
        }
        Ok(read)
    }
}

struct TappedWriter<P: tty::EventedReadWrite> {
    inner: Arc<Mutex<P>>,
}

impl<P: tty::EventedReadWrite> Write for TappedWriter<P> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("PTY writer lock poisoned"))?;
        inner.writer().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("PTY writer lock poisoned"))?;
        inner.writer().flush()
    }
}

impl<P: tty::EventedReadWrite> tty::EventedReadWrite for TappedPty<P> {
    type Reader = TappedReader<P>;
    type Writer = TappedWriter<P>;

    unsafe fn register(
        &mut self,
        poll: &Arc<polling::Poller>,
        interest: polling::Event,
        poll_opts: polling::PollMode,
    ) -> std::io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("PTY register lock poisoned"))?;
        unsafe { inner.register(poll, interest, poll_opts) }
    }

    fn reregister(
        &mut self,
        poll: &Arc<polling::Poller>,
        interest: polling::Event,
        poll_opts: polling::PollMode,
    ) -> std::io::Result<()> {
        let mut inner = self.inner.lock().map_err(|_| {
            std::io::Error::other("PTY reregister lock poisoned")
        })?;
        inner.reregister(poll, interest, poll_opts)
    }

    fn deregister(
        &mut self,
        poll: &Arc<polling::Poller>,
    ) -> std::io::Result<()> {
        let mut inner = self.inner.lock().map_err(|_| {
            std::io::Error::other("PTY deregister lock poisoned")
        })?;
        inner.deregister(poll)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        &mut self.reader
    }

    fn writer(&mut self) -> &mut Self::Writer {
        &mut self.writer
    }
}

impl<P: tty::EventedPty> tty::EventedPty for TappedPty<P> {
    fn next_child_event(&mut self) -> Option<tty::ChildEvent> {
        let mut inner = self.inner.lock().ok()?;
        inner.next_child_event()
    }
}

impl<P: tty::EventedReadWrite + OnResize> OnResize for TappedPty<P> {
    fn on_resize(&mut self, window_size: WindowSize) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.on_resize(window_size);
        }
    }
}

#[derive(Clone)]
pub struct EventProxy(mpsc::Sender<Event>);

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        let _ = self.0.send(event.clone());
    }
}

#[cfg(test)]
mod selection_text_tests {
    use super::selection_text;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::{Column, Line, Point, Side};
    use alacritty_terminal::selection::{Selection, SelectionType};
    use alacritty_terminal::term::{test::TermSize, Config, Term, TermMode};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    fn terminal() -> Term<VoidListener> {
        Term::new(Config::default(), &TermSize::new(20, 5), VoidListener)
    }

    fn write(term: &mut Term<VoidListener>, text: &str) {
        Processor::<StdSyncHandler>::new().advance(term, text.as_bytes());
    }

    #[test]
    fn copies_selection_from_alternate_screen_grid() {
        let mut term = terminal();
        write(&mut term, "\x1b[?1049h\x1b[Hnano file text\x1b[2;1Hsecond line");
        assert!(term.mode().contains(TermMode::ALT_SCREEN));

        let mut selection = Selection::new(
            SelectionType::Simple,
            Point::new(Line(0), Column(5)),
            Side::Left,
        );
        selection.update(Point::new(Line(0), Column(8)), Side::Right);
        term.selection = Some(selection);

        assert_eq!(selection_text(&term), "file");
    }
}

#[cfg(test)]
mod prompt_preservation_tests {
    use super::inject_output_preserving_prompt;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::{Dimensions, Scroll};
    use alacritty_terminal::index::{Column, Line, Point};
    use alacritty_terminal::term::cell::{Cell, Flags};
    use alacritty_terminal::term::{test::TermSize, Config, Term};
    use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor, Rgb, StdSyncHandler};

    fn terminal(columns: usize, lines: usize) -> Term<VoidListener> {
        Term::new(Config::default(), &TermSize::new(columns, lines), VoidListener)
    }

    fn write(term: &mut Term<VoidListener>, text: &str) {
        Processor::<StdSyncHandler>::new().advance(term, text.as_bytes());
    }

    fn cells(term: &Term<VoidListener>, line: Line, width: usize) -> Vec<Cell> {
        (0..width)
            .map(|column| term.grid()[Point::new(line, Column(column))].clone())
            .collect()
    }

    #[test]
    fn restores_colored_and_styled_prompt_cells_with_cursor_template() {
        let mut term = terminal(30, 5);
        write(&mut term, "\x1b[1;3;4;38;2;12;34;56;48;5;123mA\u{301}界\x1b[0;32m$ \x1b[35m");
        let cursor = term.grid().cursor.clone();
        let original = cells(&term, cursor.point.line, cursor.point.column.0);
        assert_eq!(original[0].fg, Color::Spec(Rgb { r: 12, g: 34, b: 56 }));
        assert_eq!(original[0].bg, Color::Indexed(123));
        assert!(original[0].flags.contains(Flags::BOLD | Flags::ITALIC | Flags::UNDERLINE));
        assert_eq!(original[0].zerowidth(), Some(&['\u{301}'][..]));
        assert!(original[1].flags.contains(Flags::WIDE_CHAR));
        assert!(original[2].flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(original[3].fg, Color::Named(NamedColor::Green));

        inject_output_preserving_prompt(&mut term, b"!q\r\nanswer\r\n");

        let restored = &term.grid().cursor;
        assert_eq!(cells(&term, restored.point.line, original.len()), original);
        assert_eq!(restored.point.column, cursor.point.column);
        assert_eq!(restored.template, cursor.template);
        assert_eq!(restored.charsets, cursor.charsets);
        assert_eq!(restored.input_needs_wrap, cursor.input_needs_wrap);
        let point = restored.point;
        write(&mut term, "x");
        assert_eq!(term.grid()[point].fg, Color::Named(NamedColor::Magenta));
    }

    #[test]
    fn preserves_history_and_prompt_across_follow_up_when_scrolled_back() {
        let mut term = terminal(20, 3);
        write(&mut term, "history\r\n\x1b[31m$\x1b[0m ");
        let original = cells(&term, Line(1), 2);
        inject_output_preserving_prompt(&mut term, b"!q\r\nanswer\r\n");
        assert_eq!(term.grid().history_size(), 1);
        assert_eq!(term.grid()[Point::new(Line(-1), Column(0))].c, 'h');
        assert_eq!(term.grid()[Point::new(Line(0), Column(2))].c, '!');
        assert_eq!(term.grid()[Point::new(Line(1), Column(0))].c, 'a');
        assert_eq!(cells(&term, Line(2), 2), original);

        term.scroll_display(Scroll::Delta(1));
        assert_eq!(term.grid().display_offset(), 1);
        inject_output_preserving_prompt(&mut term, b"next\r\nreply\r\n");
        assert_eq!(term.grid().display_offset(), 0);
        assert_eq!(cells(&term, Line(2), 2), original);
        assert_eq!(term.grid()[Point::new(Line(-3), Column(0))].c, 'h');
        assert_eq!(term.grid()[Point::new(Line(-2), Column(2))].c, '!');
        assert_eq!(term.grid()[Point::new(Line(0), Column(2))].c, 'n');
        assert_eq!(term.grid()[Point::new(Line(1), Column(0))].c, 'r');
    }

    #[test]
    fn preserves_pending_wrap_and_last_column_for_next_shell_output() {
        let mut term = terminal(5, 4);
        write(&mut term, "\x1b[34mABCDE");
        let cursor = term.grid().cursor.clone();
        assert!(cursor.input_needs_wrap);
        let original = cells(&term, Line(0), 5);

        inject_output_preserving_prompt(&mut term, b"!q\r\nok\r\n");

        assert_eq!(cells(&term, Line(3), 5), original);
        assert_eq!(term.grid().cursor.point.column, Column(4));
        assert!(term.grid().cursor.input_needs_wrap);
        write(&mut term, "Z");
        assert_eq!(term.grid()[Point::new(Line(2), Column(4))].c, 'E');
        assert!(term.grid()[Point::new(Line(2), Column(4))].flags.contains(Flags::WRAPLINE));
        assert_eq!(term.grid()[Point::new(Line(3), Column(0))].c, 'Z');
        assert_eq!(term.grid().cursor.point.column, Column(1));
    }

    #[test]
    fn preserves_zero_column_cursor() {
        let mut term = terminal(20, 3);
        inject_output_preserving_prompt(&mut term, b"!q\r\nanswer\r\n");
        assert_eq!(term.grid().cursor.point, Point::new(Line(2), Column(0)));
        write(&mut term, "x");
        assert_eq!(term.grid()[Point::new(Line(2), Column(0))].c, 'x');
    }
}
