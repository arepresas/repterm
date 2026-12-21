use super::App;
use crate::history::History;
use egui_term::BackendCommand;
use unicode_width::UnicodeWidthChar;

// Local-first suggestions: this pass deliberately does not add an LLM rerank,
// so ghost text and Ctrl+R never make a network request. AI questions still go
// through the explicit `!question` path documented in the README.

const HISTORY_PALETTE_LIMIT: usize = 200;

/// True when no Shift or Alt is held. egui's `consume_key` ignores extra Shift
/// and Alt modifiers, so bindings declared as `NONE` must gate them explicitly
/// or they hijack reverse completion and word/selection keys.
fn plain_modifiers(modifiers: egui::Modifiers) -> bool {
    !modifiers.shift && !modifiers.alt
}

/// `→` accepts a ghost suggestion; `Tab` stays untouched so the shell can
/// handle completion.
fn consume_ghost_accept(ctx: &egui::Context, plain: bool) -> bool {
    plain && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight))
}

/// Text written to the PTY after clearing the readline buffer.
fn history_command_text(command: &str, run: bool) -> String {
    let mut text = command.to_owned();
    if run {
        text.push('\n');
    }
    text
}

/// Moves the palette selection, clamping to the available matches.
fn move_selection(selected: usize, len: usize, up: bool, down: bool) -> usize {
    let mut selected = selected.min(len.saturating_sub(1));
    if up {
        selected = selected.saturating_sub(1);
    }
    if down {
        selected = selected.saturating_add(1).min(len.saturating_sub(1));
    }
    selected
}

/// Removes the recorded left prompt from the cursor line. A stale prompt
/// leaves the line untouched so a changed prompt can only hide suggestions,
/// never produce a false one.
fn strip_prompt<'a>(line: &'a str, prompt: Option<&str>) -> &'a str {
    prompt
        .filter(|prompt| !prompt.is_empty())
        .and_then(|prompt| line.strip_prefix(prompt))
        .unwrap_or(line)
}

pub(super) struct HistoryState {
    pub(super) history: History,
    pub(super) dismissed: Option<(u64, String)>,
    pub(super) palette: HistoryPalette,
    enabled: bool,
    loaded: bool,
    /// When the line was last edited. The PTY echo may not have landed yet, so
    /// accepting a stale suggestion is delayed briefly after an edit.
    last_edit: Option<std::time::Instant>,
}

impl HistoryState {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            history: if enabled {
                History::load()
            } else {
                History::default()
            },
            dismissed: None,
            palette: HistoryPalette::default(),
            enabled,
            loaded: enabled,
            last_edit: None,
        }
    }

    /// Loads the history file on the first transition to enabled. Without this
    /// a user who turns the setting on mid-session would only see commands
    /// recorded after the change.
    pub(super) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if enabled && !self.loaded {
            self.history = History::load();
            self.loaded = true;
        }
    }

    pub(super) fn record(&mut self, command: &str) {
        if self.enabled {
            self.history.record(command);
        }
    }
}

#[derive(Default)]
pub(super) struct HistoryPalette {
    pub(super) open: bool,
    pane_id: Option<u64>,
    query: String,
    focus: bool,
    selected: usize,
    matches: Vec<String>,
    cached_query: Option<String>,
}

pub(super) struct Ghost {
    pane_id: u64,
    input: String,
    suffix: String,
}

impl App {
    pub(super) fn open_history_palette(&mut self, ctx: &egui::Context) {
        if self.crash_snapshot.is_some()
            || self
                .chat()
                .is_some_and(|chat| chat.rx.is_some() || chat.turn.is_some())
            || self.inline_agent_open
            || self.agent_conversation
            || !self.settings.history_suggestions
        {
            return;
        }
        if self.search.open {
            self.search.close();
        }
        self.picker = None;
        self.palette.open = false;
        self.history.palette.open = true;
        self.history.palette.pane_id = self.tabs.active_pane_id();
        self.history.palette.query.clear();
        self.history.palette.focus = true;
        self.history.palette.selected = 0;
        self.history.palette.cached_query = None;
        ctx.request_repaint();
    }

    /// Ctrl+R opens a fuzzy history palette. Enter inserts the command;
    /// Shift+Enter inserts and runs it. Nothing is executed automatically.
    pub(super) fn show_history_palette(&mut self, ctx: &egui::Context) {
        if !self.history.palette.open {
            return;
        }
        if self.crash_snapshot.is_some()
            || !self.settings.history_suggestions
            || self.tabs.chat_open()
            || self.settings_open
            || self.picker.is_some()
            || self.chat().is_some_and(|chat| chat.pending_exec.is_some())
            || self.pending_close_pane.is_some()
        {
            self.history.palette.open = false;
            return;
        }
        let modifiers = ctx.input(|input| input.modifiers);
        let plain = plain_modifiers(modifiers);
        let escape = plain
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if escape {
            self.history.palette.open = false;
            return;
        }
        let shift_enter = modifiers.shift
            && !modifiers.alt
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter));
        let enter = !shift_enter
            && plain
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let up = plain
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp));
        let down = plain
            && ctx
                .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown));

        if self.history.palette.cached_query.as_deref() != Some(self.history.palette.query.as_str())
        {
            let query = self.history.palette.query.clone();
            self.history.palette.matches =
                self.history.history.search(&query, HISTORY_PALETTE_LIMIT);
            self.history.palette.cached_query = Some(query);
            self.history.palette.selected = 0;
        }
        self.history.palette.selected = move_selection(
            self.history.palette.selected,
            self.history.palette.matches.len(),
            up,
            down,
        );

        let matches = self.history.palette.matches.clone();
        let mut selected = self
            .history
            .palette
            .selected
            .min(matches.len().saturating_sub(1));
        let mut clicked = None;
        super::viewport::fit_fixed_window(
            egui::Window::new("History")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0]),
            ctx,
            [520.0, 340.0],
        )
        .show(ctx, |ui| {
            egui::Panel::bottom("history-footer")
                .frame(egui::Frame::NONE)
                .show_separator_line(false)
                .show(ui, |ui| {
                    ui.weak("Enter inserts · Shift+Enter runs · Esc closes");
                });
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.history.palette.query)
                            .hint_text("Search shell history…")
                            .desired_width(f32::INFINITY),
                    );
                    if self.history.palette.focus {
                        edit.request_focus();
                        self.history.palette.focus = false;
                    }
                    ui.separator();
                    if matches.is_empty() {
                        ui.weak("No matching command");
                    }
                    egui::ScrollArea::both()
                        .id_salt("history-list")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (index, command) in matches.iter().enumerate() {
                                let response = ui.selectable_label(
                                    index == selected,
                                    egui::RichText::new(command).monospace(),
                                );
                                if index == selected {
                                    response.scroll_to_me(Some(egui::Align::Center));
                                }
                                if response.clicked() {
                                    selected = index;
                                    clicked = Some(command.clone());
                                }
                            }
                        });
                });
        });
        self.history.palette.selected = selected;

        let typed = self.history.palette.query.trim();
        let fallback = matches
            .is_empty()
            .then(|| (!typed.is_empty()).then(|| typed.to_owned()))
            .flatten();
        let choice = clicked
            .or_else(|| {
                (enter || shift_enter)
                    .then(|| matches.get(selected).cloned())
                    .flatten()
            })
            .or_else(|| (enter || shift_enter).then_some(fallback).flatten());
        if let Some(command) = choice {
            self.apply_history_command(&command, shift_enter, ctx);
        }
    }

    fn refresh_history_task_state(&mut self, pane_id: u64) {
        let threshold = self
            .settings
            .notify_threshold_secs
            .map(std::time::Duration::from_secs);
        for task in self
            .tabs
            .refresh_task_state(pane_id, threshold, std::time::Instant::now())
        {
            self.notify_task(task);
        }
    }

    fn apply_history_command(&mut self, command: &str, run: bool, ctx: &egui::Context) {
        // The palette is not modal: only write into the pane it opened on, and
        // only while that pane is still the active one at a shell prompt.
        let Some(pane_id) = self.history.palette.pane_id else {
            self.history.palette.open = false;
            return;
        };
        // A command may have started since the last 200 ms poll; refresh before
        // trusting the idle state so the suffix never lands in its stdin.
        self.refresh_history_task_state(pane_id);
        if self.tabs.active_pane_id() != Some(pane_id) || !self.tabs.pane_history_available(pane_id)
        {
            self.history.palette.open = false;
            ctx.request_repaint();
            return;
        }
        if let Some(pane) = self.tabs.pane_mut(pane_id) {
            // Clear the whole readline buffer from any cursor position, not
            // just the part before the cursor like Ctrl+U.
            pane.backend
                .process_command(BackendCommand::Write(vec![0x01, 0x0b]));
            pane.backend.process_command(BackendCommand::Write(
                history_command_text(command, run).into_bytes(),
            ));
        }
        self.tabs.note_user_input(pane_id);
        self.history.palette.open = false;
        ctx.request_repaint();
    }

    /// Handles ghost text and Ctrl+R before the terminal consumes the events.
    /// Returns the visible suggestion so the render pass can paint it.
    pub(super) fn handle_history_keys(
        &mut self,
        ctx: &egui::Context,
        terminal_focused: bool,
    ) -> Option<Ghost> {
        if !terminal_focused
            || !self.settings.history_suggestions
            || self.inline_agent_open
            || self.agent_conversation
            || self.pane_prefix
            || self.tabs.broadcast_active()
        {
            return None;
        }
        let pane_id = self.tabs.active_pane_id()?;

        // `pane.task` is refreshed by the 200 ms poll and by a later phase of
        // the frame. Read this pane's markers now so a command that just
        // started cannot still look idle to Ctrl+R or ghost accept.
        self.refresh_history_task_state(pane_id);

        // Check Ctrl+R before reading the input line: a right prompt or an
        // inline shell suggestion after the cursor must not disable the
        // palette. Only a running task or a full-screen app falls through.
        if !self.history.history.is_empty()
            && self.tabs.pane_history_available(pane_id)
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::R))
        {
            ctx.input_mut(|input| {
                input.events.retain(|event| {
                    !matches!(event, egui::Event::Text(text) if text.eq_ignore_ascii_case("r"))
                });
            });
            self.open_history_palette(ctx);
            return None;
        }

        // The input line is read from the previous frame. Skip ghost handling
        // on frames that edit the line so `→` can never accept a suffix
        // computed before this frame's text landed.
        let line_changing = ctx.input(|input| {
            input.events.iter().any(|event| match event {
                egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Ime(_) => true,
                egui::Event::Key {
                    key:
                        egui::Key::Backspace
                        | egui::Key::Delete
                        | egui::Key::ArrowLeft
                        | egui::Key::ArrowUp
                        | egui::Key::ArrowDown
                        | egui::Key::Home
                        | egui::Key::End,
                    pressed: true,
                    ..
                } => true,
                egui::Event::Key {
                    key:
                        egui::Key::W
                        | egui::Key::U
                        | egui::Key::K
                        | egui::Key::A
                        | egui::Key::B
                        | egui::Key::D
                        | egui::Key::E
                        | egui::Key::F
                        | egui::Key::H,
                    pressed: true,
                    modifiers,
                    ..
                } => modifiers.command || modifiers.ctrl,
                // Enter submits the line, so a following `→` must never accept
                // a suffix computed from the previous frame.
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    ..
                } => true,
                _ => false,
            })
        });
        if line_changing {
            self.history.last_edit = Some(std::time::Instant::now());
            return None;
        }
        // The PTY echo for the previous edit may still be in flight. Wait a
        // moment before accepting so the suffix is computed from the line the
        // shell actually holds.
        if self.history.last_edit.is_some_and(|last| {
            std::time::Instant::now().duration_since(last) < std::time::Duration::from_millis(30)
        }) {
            return None;
        }

        let line = self.tabs.pane_ghost_input_line(pane_id)?;
        let prompt = self.tabs.pane_prompt_prefix(pane_id);
        let input = strip_prompt(&line, prompt.as_deref()).to_owned();

        if self
            .history
            .dismissed
            .as_ref()
            .is_some_and(|(id, line)| *id == pane_id && *line == input)
        {
            return None;
        }
        let suggestion = self.history.history.suggest(&input)?;
        let ghost = Ghost {
            pane_id,
            input: input.clone(),
            suffix: suggestion.suffix,
        };

        let plain = ctx.input(|input| plain_modifiers(input.modifiers));
        if plain
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.history.dismissed = Some((pane_id, input));
            return None;
        }
        let accept = consume_ghost_accept(ctx, plain);
        if accept {
            if let Some(pane) = self.tabs.pane_mut(pane_id) {
                pane.backend
                    .process_command(BackendCommand::Write(ghost.suffix.clone().into_bytes()));
            }
            self.tabs.note_user_input(pane_id);
            // The PTY echo lands next frame; hide the stale suggestion until
            // then so it is not drawn twice.
            self.history.dismissed = Some((pane_id, ghost.input.clone()));
            ctx.request_repaint();
            return None;
        }
        Some(ghost)
    }
}

pub(super) fn paint_ghost(
    painter: &egui::Painter,
    rect: egui::Rect,
    pane_id: u64,
    ghost: &Ghost,
    content: &egui_term::RenderableContent,
    font: &egui_term::TerminalFont,
    color: egui::Color32,
) {
    if ghost.pane_id != pane_id {
        return;
    }
    let cell_width = content.terminal_size.cell_width as f32;
    let cell_height = content.terminal_size.cell_height as f32;
    if cell_width <= 0.0 || cell_height <= 0.0 {
        return;
    }
    let cursor = content.grid.cursor.point;
    let line = cursor.line.0 + content.grid.display_offset() as i32;
    let x = rect.min.x + cursor.column.0 as f32 * cell_width;
    let y = rect.min.y + line as f32 * cell_height;
    if y < rect.top() || y + cell_height > rect.bottom() {
        return;
    }
    let painter = painter.with_clip_rect(rect);
    let mut column = 0usize;
    for ch in ghost.suffix.chars() {
        let width = UnicodeWidthChar::width(ch).unwrap_or(1);
        if ch != ' ' && ch != '\t' {
            painter.text(
                egui::pos2(x + (column as f32 + 0.5) * cell_width, y),
                egui::Align2::CENTER_TOP,
                ch,
                font.font_type(),
                color,
            );
        }
        column = column.saturating_add(width);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_bindings_reject_shift_and_alt_variants() {
        assert!(plain_modifiers(egui::Modifiers::NONE));
        assert!(!plain_modifiers(egui::Modifiers::SHIFT));
        assert!(!plain_modifiers(egui::Modifiers::ALT));
        assert!(!plain_modifiers(
            egui::Modifiers::SHIFT | egui::Modifiers::ALT
        ));
        // Ctrl/Cmd are matched exactly by consume_key, so they are not gated.
        assert!(plain_modifiers(egui::Modifiers::CTRL));
    }

    #[test]
    fn history_command_text_adds_a_newline_only_when_running() {
        assert_eq!(history_command_text("git status", false), "git status");
        assert_eq!(history_command_text("git status", true), "git status\n");
    }

    #[test]
    fn strip_prompt_removes_the_recorded_left_prompt() {
        assert_eq!(
            strip_prompt("user@host:~$ git st", Some("user@host:~$ ")),
            "git st"
        );
        assert_eq!(strip_prompt("git st", Some("other$ ")), "git st");
        assert_eq!(strip_prompt("git st", Some("")), "git st");
        assert_eq!(strip_prompt("git st", None), "git st");
    }

    #[test]
    fn palette_selection_clamps_to_available_matches() {
        assert_eq!(move_selection(0, 3, false, true), 1);
        assert_eq!(move_selection(2, 3, false, true), 2);
        assert_eq!(move_selection(0, 3, true, false), 0);
        assert_eq!(move_selection(2, 3, true, false), 1);
        assert_eq!(move_selection(9, 3, true, false), 1);
        assert_eq!(move_selection(0, 0, false, true), 0);
    }

    #[test]
    fn ghost_accept_uses_arrow_right_and_leaves_tab_for_the_shell() {
        fn key_event(key: egui::Key) -> egui::Event {
            egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }
        }

        for (key, expected_accept, expected_remaining) in
            [(egui::Key::Tab, false, 1), (egui::Key::ArrowRight, true, 0)]
        {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                events: vec![key_event(key)],
                ..Default::default()
            };
            let mut accepted = false;
            let mut remaining = 0;
            let output = ctx.run_pass(input, |ctx| {
                accepted = consume_ghost_accept(ctx, true);
                remaining = ctx.input(|input| input.events.len());
            });
            output.drop_without_applying_deltas();
            assert_eq!(accepted, expected_accept, "key {key:?}");
            assert_eq!(remaining, expected_remaining, "key {key:?}");
        }
    }

    #[test]
    fn settings_gate_keeps_history_off_until_enabled() {
        let mut state = HistoryState::new(false);
        assert!(state.history.is_empty());
        state.record("not-recorded-while-disabled");
        assert!(state.history.is_empty());
    }
}
