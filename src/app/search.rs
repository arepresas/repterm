use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Point;
use egui::{Color32, Pos2, Rect, Vec2};
use egui_term::{RenderableContent, SearchMatch, SearchResult};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Wait for typing to settle before starting a background search. The debounce
/// avoids launching a scan for every keystroke; `MAX_SEARCH_MATCHES` bounds the
/// result delivered back to the UI thread.
pub const SEARCH_DEBOUNCE: Duration = Duration::from_millis(100);
pub const MAX_SEARCH_MATCHES: usize = 5_000;

const HIGHLIGHT: Color32 = Color32::from_rgba_unmultiplied_const(255, 210, 0, 90);
const CURRENT_HIGHLIGHT: Color32 = Color32::from_rgba_unmultiplied_const(255, 140, 0, 140);
const MINIMAP_HIGHLIGHT: Color32 = Color32::from_rgb(210, 170, 0);
const MINIMAP_CURRENT: Color32 = Color32::from_rgb(255, 140, 0);

#[derive(Default)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub matches: Vec<SearchMatch>,
    pub current: usize,
    pub total_lines: usize,
    pub screen_lines: usize,
    pub truncated: bool,
    pub error: Option<String>,
    pub dirty: bool,
    pub last_edit: Option<Instant>,
    pub focus_requested: bool,
    pub scroll_request: Option<Point>,
    /// Whether the next result delivery should scroll to the current match.
    /// Only explicit query/option changes request this; background refreshes
    /// triggered by terminal output leave the user's viewport alone.
    pub scroll_to_current: bool,
    pub grid_columns: usize,
    pub grid_screen_lines: usize,
    pub pane_id: Option<u64>,
    pub generation: u64,
    pub pending: bool,
    pub receiver: Option<Receiver<(u64, Result<SearchResult, String>)>>,
    pub cancel: Option<Arc<AtomicBool>>,
}

impl SearchState {
    pub fn open(&mut self, regex: bool) {
        self.open = true;
        self.regex = regex;
        self.focus_requested = true;
        self.scroll_to_current = true;
        self.mark_dirty();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.focus_requested = false;
        self.scroll_request = None;
        self.scroll_to_current = false;
        self.cancel_in_flight();
        self.generation = self.generation.wrapping_add(1);
    }

    fn cancel_in_flight(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.pending = false;
        self.receiver = None;
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        self.last_edit = Some(Instant::now());
        // Invalidate any in-flight search so its stale grid indices are not
        // applied after the query, options or terminal output changed.
        self.cancel_in_flight();
        self.generation = self.generation.wrapping_add(1);
    }

    /// A query or option change selects the first match, unlike a stale-output
    /// refresh which keeps the current match when possible.
    pub fn query_changed(&mut self) {
        self.current = 0;
        self.scroll_to_current = true;
        self.mark_dirty();
    }

    /// Enter/F3 should bypass the debounce, while keeping the current result.
    pub fn force(&mut self) {
        self.dirty = true;
        self.last_edit = None;
        self.scroll_to_current = true;
        self.cancel_in_flight();
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn clear_results(&mut self) {
        if !self.matches.is_empty() || self.current != 0 || self.truncated || self.error.is_some() {
            self.matches.clear();
            self.current = 0;
            self.truncated = false;
            self.error = None;
        }
        self.scroll_request = None;
        self.scroll_to_current = false;
        self.dirty = false;
        self.last_edit = None;
        self.cancel_in_flight();
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn set_results(&mut self, pane_id: u64, result: SearchResult) {
        self.matches = result.matches;
        self.total_lines = result.total_lines;
        self.screen_lines = result.screen_lines;
        self.truncated = result.truncated;
        self.error = None;
        self.dirty = false;
        self.last_edit = None;
        self.pane_id = Some(pane_id);
        self.cancel = None;
        if self.current >= self.matches.len() {
            self.current = 0;
        }
        if std::mem::take(&mut self.scroll_to_current) {
            self.scroll_request = self.matches.get(self.current).map(|found| found.start);
        }
    }

    pub fn set_error(&mut self, pane_id: u64, error: String) {
        self.matches.clear();
        self.current = 0;
        self.truncated = false;
        self.error = Some(error);
        self.dirty = false;
        self.last_edit = None;
        self.pane_id = Some(pane_id);
        self.cancel = None;
        self.scroll_request = None;
        self.scroll_to_current = false;
    }

    pub fn navigate(&mut self, delta: isize) {
        if self.matches.is_empty() {
            return;
        }
        let len = self.matches.len() as isize;
        self.current = ((self.current as isize + delta).rem_euclid(len)) as usize;
        self.scroll_request = self.matches.get(self.current).map(|found| found.start);
    }

    pub fn counter(&self) -> String {
        if self.matches.is_empty() {
            "0/0".to_owned()
        } else if self.truncated {
            format!("{}/{}+", self.current + 1, self.matches.len())
        } else {
            format!("{}/{}", self.current + 1, self.matches.len())
        }
    }
}

/// Paints highlight rectangles over the terminal cells and the match dots on
/// the right edge. It runs after the terminal widget so the translucent colours
/// sit on top of the rendered text.
pub fn paint(
    painter: &egui::Painter,
    rect: Rect,
    content: &RenderableContent,
    state: &SearchState,
) {
    if !state.open || state.dirty || state.pending || state.matches.is_empty() {
        return;
    }
    let cell_width = content.terminal_size.cell_width as f32;
    let cell_height = content.terminal_size.cell_height as f32;
    if cell_width <= 0.0 || cell_height <= 0.0 {
        return;
    }
    let offset = content.grid.display_offset() as i32;
    let top = -offset;
    let bottom = top + content.grid.screen_lines() as i32 - 1;
    let columns = content.grid.columns();
    let painter = painter.with_clip_rect(rect);

    for (index, found) in state.matches.iter().enumerate() {
        let start_line = found.start.line.0;
        let end_line = found.end.line.0;
        if end_line < top || start_line > bottom {
            continue;
        }
        let color = if index == state.current {
            CURRENT_HIGHLIGHT
        } else {
            HIGHLIGHT
        };
        for line in start_line.max(top)..=end_line.min(bottom) {
            let start_column = if line == start_line {
                found.start.column.0
            } else {
                0
            };
            let end_column = if line == end_line {
                found.end.column.0
            } else {
                columns.saturating_sub(1)
            };
            if end_column < start_column {
                continue;
            }
            let min = Pos2::new(
                rect.left() + start_column as f32 * cell_width,
                rect.top() + (line - top) as f32 * cell_height,
            );
            let size = Vec2::new(
                (end_column - start_column + 1) as f32 * cell_width,
                cell_height,
            );
            painter.rect_filled(Rect::from_min_size(min, size), 0.0, color);
        }
    }

    paint_minimap(&painter, rect, state);
}

fn paint_minimap(painter: &egui::Painter, rect: Rect, state: &SearchState) {
    let gutter = Rect::from_min_max(
        Pos2::new(rect.right() - 5.0, rect.top()),
        Pos2::new(rect.right() - 1.0, rect.bottom()),
    );
    painter.rect_filled(gutter, 1.0, Color32::from_black_alpha(70));
    let total = state.total_lines.max(1) as f32;
    let first_line = -(state.total_lines.saturating_sub(state.screen_lines) as i32);
    for (index, found) in state.matches.iter().enumerate() {
        let relative = ((found.start.line.0 - first_line) as f32 / total).clamp(0.0, 1.0);
        let center = Pos2::new(gutter.center().x, gutter.top() + relative * gutter.height());
        let current = index == state.current;
        painter.circle_filled(
            center,
            if current { 2.2 } else { 1.2 },
            if current {
                MINIMAP_CURRENT
            } else {
                MINIMAP_HIGHLIGHT
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::index::{Column, Line};

    fn found(line: i32, column: usize) -> SearchMatch {
        let point = Point::new(Line(line), Column(column));
        SearchMatch {
            start: point,
            end: point,
        }
    }

    fn result(matches: Vec<SearchMatch>) -> SearchResult {
        SearchResult {
            matches,
            total_lines: 100,
            screen_lines: 20,
            truncated: false,
        }
    }

    #[test]
    fn navigation_wraps_and_requests_a_scroll() {
        let mut state = SearchState::default();
        state.set_results(7, result(vec![found(-10, 2), found(0, 4)]));
        state.navigate(1);
        assert_eq!(state.current, 1);
        assert_eq!(state.scroll_request, Some(found(0, 4).start));
        state.navigate(1);
        assert_eq!(state.current, 0);
        state.navigate(-1);
        assert_eq!(state.current, 1);
    }

    #[test]
    fn counter_reports_current_and_total_with_truncation() {
        let mut state = SearchState::default();
        state.set_results(1, result(vec![found(-1, 0), found(0, 0)]));
        assert_eq!(state.counter(), "1/2");
        state.navigate(1);
        assert_eq!(state.counter(), "2/2");
        state.truncated = true;
        assert_eq!(state.counter(), "2/2+");
    }

    #[test]
    fn empty_results_clear_the_current_match() {
        let mut state = SearchState::default();
        state.set_results(1, result(vec![found(0, 0)]));
        state.current = 3;
        state.set_results(1, result(Vec::new()));
        assert_eq!(state.current, 0);
        assert_eq!(state.counter(), "0/0");
        assert_eq!(state.scroll_request, None);
    }

    #[test]
    fn background_refresh_keeps_the_viewport_but_query_changes_scroll() {
        let mut state = SearchState::default();
        state.open(false);
        state.set_results(1, result(vec![found(-10, 2), found(0, 4)]));
        // `update_search` consumes the request after the results arrive.
        assert_eq!(state.scroll_request.take(), Some(found(-10, 2).start));

        // Output-triggered refreshes must not yank the viewport back.
        state.mark_dirty();
        state.set_results(1, result(vec![found(-10, 2), found(0, 4)]));
        assert_eq!(state.scroll_request, None);

        // An explicit query/option change selects and reveals the first match.
        state.query_changed();
        state.set_results(1, result(vec![found(-10, 2), found(0, 4)]));
        assert_eq!(state.scroll_request, Some(found(-10, 2).start));
    }
}
