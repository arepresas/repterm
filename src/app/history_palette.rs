use super::App;
use crate::history::History;
use egui_term::BackendCommand;

// Local-first suggestions: this pass deliberately does not add an LLM rerank,
// so ghost text and Ctrl+R never make a network request. AI questions still go
// through the explicit `!question` path documented in the README.

const HISTORY_PALETTE_LIMIT: usize = 200;

pub(super) struct HistoryState {
    pub(super) history: History,
    pub(super) dismissed: Option<(u64, String)>,
    pub(super) palette: HistoryPalette,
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
        }
    }

    pub(super) fn record(&mut self, command: &str) {
        self.history.record(command);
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
            || self.chat.rx.is_some()
            || self.chat.turn.is_some()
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
            || self.chat.pending_exec.is_some()
            || self.pending_close_pane.is_some()
        {
            self.history.palette.open = false;
            return;
        }
        let escape =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if escape {
            self.history.palette.open = false;
            return;
        }
        let shift_enter =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter));
        let enter = !shift_enter
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let up =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp));
        let down =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown));

        if self.history.palette.cached_query.as_deref() != Some(self.history.palette.query.as_str())
        {
            let query = self.history.palette.query.clone();
            self.history.palette.matches =
                self.history.history.search(&query, HISTORY_PALETTE_LIMIT);
            self.history.palette.cached_query = Some(query);
            self.history.palette.selected = 0;
        }
        if up {
            self.history.palette.selected = self.history.palette.selected.saturating_sub(1);
        }
        if down {
            self.history.palette.selected = self
                .history
                .palette
                .selected
                .saturating_add(1)
                .min(self.history.palette.matches.len().saturating_sub(1));
        }

        let matches = self.history.palette.matches.clone();
        let mut selected = self
            .history
            .palette
            .selected
            .min(matches.len().saturating_sub(1));
        let mut clicked = None;
        egui::Window::new("History")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0])
            .fixed_size([520.0, 340.0])
            .show(ctx, |ui| {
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
                egui::ScrollArea::vertical()
                    .max_height(280.0)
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
                ui.weak("Enter inserts · Shift+Enter runs · Esc closes");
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

    fn apply_history_command(&mut self, command: &str, run: bool, ctx: &egui::Context) {
        // The palette is not modal: only write into the pane it opened on, and
        // only while that pane is still the active one at a shell prompt.
        let Some(pane_id) = self.history.palette.pane_id else {
            self.history.palette.open = false;
            return;
        };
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
            let mut text = command.to_owned();
            if run {
                text.push('\n');
            }
            pane.backend
                .process_command(BackendCommand::Write(text.into_bytes()));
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
        // on frames that type or paste so `Tab` / `→` can never accept a
        // suffix computed before this frame's text landed.
        let line_changing = ctx.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Text(_) | egui::Event::Paste(_)))
        });
        if line_changing {
            return None;
        }

        let input = self.tabs.pane_ghost_input_line(pane_id)?;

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

        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.history.dismissed = Some((pane_id, input));
            return None;
        }
        let accept = ctx.input_mut(|input| {
            input.consume_key(egui::Modifiers::NONE, egui::Key::Tab)
                || input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)
        });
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
    for (index, ch) in ghost.suffix.chars().enumerate() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        painter.text(
            egui::pos2(x + (index as f32 + 0.5) * cell_width, y),
            egui::Align2::CENTER_TOP,
            ch,
            font.font_type(),
            color,
        );
    }
}
