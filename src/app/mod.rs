mod chat;
mod chat_ui;
mod context;
mod footer;
mod git_panel;
mod keymap;
mod settings;
mod tools_turn;

pub use chat::ChatState;
#[allow(unused_imports)]
pub use tools_turn::{PermissionDecision, PermissionRequest, ToolTurn};

use crate::events::{classify, Action};
use crate::fonts::FontCatalog;
use crate::gitinfo::{expand_home, BranchInfo, RepoStatus};
use crate::llm::new_session_id;
use crate::notifications::{self, TaskBadge};
use crate::session::SessionStats;
use crate::settings::{CursorStyle, Settings};
use crate::tabs::{SplitAxis, Tabs};
use crate::theme::{self, Theme};
use crate::tools::PermissionKey;
use egui_term::{CursorStyle as TerminalCursorStyle, FontSettings, TerminalFont, TerminalView};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;

use footer::FOOTER_MIN_WIDTH;
use git_panel::{show_repo_bar, ChangesState, DiffKey, Picker};
use keymap::{
    apply_action, clipboard_shortcut_events, close_pane, close_tab, ctrl_backspace_bindings,
    is_clipboard_paste_shortcut, read_clipboard,
};
use settings::SettingsForm;
use tools_turn::permission_pending;

const TAB_TITLE_CHARS: usize = 32;

pub struct App {
    tabs: Tabs,
    repo: Option<RepoStatus>,
    repo_path: Option<String>,
    probe_tx: std::sync::mpsc::Sender<(String, RepoStatus)>,
    probe_rx: std::sync::mpsc::Receiver<(String, RepoStatus)>,
    probing: bool,
    last_probe: Option<std::time::Instant>,
    picker: Option<Picker>,
    branch_tx: std::sync::mpsc::Sender<(String, Vec<BranchInfo>)>,
    branch_rx: std::sync::mpsc::Receiver<(String, Vec<BranchInfo>)>,
    changes: HashMap<u64, ChangesState>,
    diff_tx: std::sync::mpsc::Sender<(u64, DiffKey, Vec<String>)>,
    diff_rx: std::sync::mpsc::Receiver<(u64, DiffKey, Vec<String>)>,
    chat_open: bool,
    chat: ChatState,
    chat_focus: bool,
    settings: Settings,
    themes: Vec<Theme>,
    theme: Theme,
    fonts: FontCatalog,
    applied_font: Option<String>,
    settings_open: bool,
    settings_form: SettingsForm,
    settings_snapshot: Option<Settings>,
    settings_include_terminal: bool,
    settings_send_session_id: bool,
    settings_selection_shift: bool,
    settings_show_footer: bool,
    settings_notify_threshold: Option<u64>,
    settings_focus_on_click: bool,
    settings_save_error: Option<String>,
    notification_focus_tx: std::sync::mpsc::Sender<u64>,
    notification_focus_rx: std::sync::mpsc::Receiver<u64>,
    session_id: String,
    inline_agent_open: bool,
    agent_conversation: bool,
    agent_pane: Option<u64>,
    agent_typed: String,
    agent_output_committed: bool,
    agent_history: Vec<String>,
    model_rx: Option<Receiver<Result<Vec<String>, String>>>,
    model_list: Option<Vec<String>>,
    model_error: Option<String>,
    models_loading: bool,
    allowed_tools: HashSet<PermissionKey>,
    copy_toast: Option<std::time::Instant>,
    stats: SessionStats,
    pane_prefix: bool,
    pending_close_pane: Option<u64>,
}
impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let settings = crate::settings::load();
        let mut tabs = Tabs::new();
        tabs.add(
            &cc.egui_ctx,
            settings.notify_threshold_secs.is_some() && notifications::supported(),
        )?;
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        let (branch_tx, branch_rx) = std::sync::mpsc::channel();
        let (diff_tx, diff_rx) = std::sync::mpsc::channel();
        let (notification_focus_tx, notification_focus_rx) = std::sync::mpsc::channel();
        let themes = theme::load_all();
        let theme = theme::find(&themes, &settings.theme);
        let mut app = Self {
            tabs,
            repo: None,
            repo_path: None,
            probe_tx,
            probe_rx,
            probing: false,
            last_probe: None,
            picker: None,
            branch_tx,
            branch_rx,
            changes: HashMap::new(),
            diff_tx,
            diff_rx,
            chat_open: false,
            chat: ChatState::new(),
            chat_focus: false,
            settings: settings.clone(),
            themes,
            theme,
            fonts: FontCatalog::load(),
            applied_font: None,
            settings_open: false,
            settings_form: SettingsForm::from_settings(&settings),
            settings_snapshot: None,
            settings_include_terminal: settings.include_terminal_context,
            settings_send_session_id: settings.send_session_id,
            settings_selection_shift: settings.selection_requires_shift,
            settings_show_footer: settings.show_footer,
            settings_notify_threshold: settings.notify_threshold_secs,
            settings_focus_on_click: settings.focus_on_notification_click,
            settings_save_error: None,
            notification_focus_tx,
            notification_focus_rx,
            session_id: new_session_id(),
            inline_agent_open: false,
            agent_conversation: false,
            agent_pane: None,
            agent_typed: String::new(),
            agent_output_committed: false,
            agent_history: Vec::new(),
            model_rx: None,
            model_list: None,
            model_error: None,
            models_loading: false,
            allowed_tools: HashSet::new(),
            copy_toast: None,
            stats: SessionStats::new(),
            pane_prefix: false,
            pending_close_pane: None,
        };
        app.apply_appearance(&cc.egui_ctx);
        Ok(app)
    }

    fn apply_appearance(&mut self, ctx: &egui::Context) {
        self.theme = theme::find(&self.themes, &self.settings.theme);
        let visuals = self.theme.visuals();
        let font = egui::FontId::monospace(self.settings.font_size);
        ctx.all_styles_mut(|style| {
            style.visuals = visuals.clone();
            style
                .text_styles
                .insert(egui::TextStyle::Monospace, font.clone());
        });

        if self.applied_font.as_deref() != Some(self.settings.font_family.as_str()) {
            self.fonts.apply(ctx, &self.settings.font_family);
            self.applied_font = Some(self.settings.font_family.clone());
        }
    }

    fn terminal_font(&self) -> TerminalFont {
        TerminalFont::new(FontSettings {
            font_type: egui::FontId::monospace(self.settings.font_size),
            line_height: self.settings.line_height,
            ligatures: self.settings.ligatures,
        })
    }

    fn terminal_cursor(&self) -> (TerminalCursorStyle, bool) {
        let style = match self.settings.cursor_style {
            CursorStyle::Block => TerminalCursorStyle::Block,
            CursorStyle::Beam => TerminalCursorStyle::Beam,
            CursorStyle::Underline => TerminalCursorStyle::Underline,
        };
        (style, self.settings.cursor_blink)
    }
    fn add_tab(&mut self, ctx: &egui::Context) {
        let notifications_enabled =
            self.settings.notify_threshold_secs.is_some() && notifications::supported();
        if let Err(err) = self.tabs.add(ctx, notifications_enabled) {
            log::error!("failed to add tab: {err}");
        }
    }
    fn active_cwd(&self) -> Option<String> {
        let id = self.tabs.active()?;
        let title = self.tabs.title(id)?;
        expand_home(title, std::env::var("HOME").ok().as_deref())
    }

    fn split_pane(&mut self, ctx: &egui::Context, axis: SplitAxis) {
        let cwd = self
            .active_cwd()
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_dir());
        if let Err(err) = self.tabs.split(
            ctx,
            axis,
            cwd,
            self.settings.notify_threshold_secs.is_some() && notifications::supported(),
        ) {
            log::error!("failed to split pane: {err}");
        }
    }

    fn close_active_pane(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.tabs.active_pane_id() {
            if self.tabs.pane_running(id) {
                self.pending_close_pane = Some(id);
            } else {
                close_pane(ctx, &mut self.tabs, id);
            }
        }
    }

    fn show_close_pane_confirm(&mut self, ctx: &egui::Context) {
        let Some(id) = self.pending_close_pane else {
            return;
        };
        let title = self.tabs.pane_title(id).unwrap_or("shell").to_owned();
        let mut confirm = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("repterm-close-pane")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.strong("Close pane with a running process?");
            ui.add_space(6.0);
            ui.label(format!(
                "A process is still running in “{title}”. Closing the pane will end it."
            ));
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Close pane").clicked() {
                    confirm = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if modal.backdrop_response.clicked()
            || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            cancel = true;
        }
        if confirm {
            self.pending_close_pane = None;
            close_pane(ctx, &mut self.tabs, id);
        } else if cancel {
            self.pending_close_pane = None;
        }
    }

    fn handle_pane_prefix(&mut self, ctx: &egui::Context) {
        let none = egui::Modifiers::NONE;
        let key = ctx.input_mut(|input| {
            let key = [
                egui::Key::V,
                egui::Key::H,
                egui::Key::X,
                egui::Key::B,
                egui::Key::ArrowLeft,
                egui::Key::ArrowUp,
                egui::Key::ArrowRight,
                egui::Key::ArrowDown,
                egui::Key::Escape,
            ]
            .into_iter()
            .find(|key| input.consume_key(none, *key))?;
            let text = match key {
                egui::Key::V => Some("v"),
                egui::Key::H => Some("h"),
                egui::Key::X => Some("x"),
                egui::Key::B => Some("b"),
                _ => None,
            };
            if let Some(text) = text {
                if let Some(index) = input.events.iter().position(|event| {
                    matches!(event, egui::Event::Text(value) if value.eq_ignore_ascii_case(text))
                }) {
                    input.events.remove(index);
                }
            }
            Some(key)
        });
        match key {
            Some(egui::Key::V) => self.split_pane(ctx, SplitAxis::Vertical),
            Some(egui::Key::H) => self.split_pane(ctx, SplitAxis::Horizontal),
            Some(egui::Key::X) => self.close_active_pane(ctx),
            Some(egui::Key::B) => {
                self.tabs.toggle_broadcast();
            }
            Some(egui::Key::ArrowLeft | egui::Key::ArrowUp) => {
                self.tabs.select_pane_relative(-1);
            }
            Some(egui::Key::ArrowRight | egui::Key::ArrowDown) => {
                self.tabs.select_pane_relative(1);
            }
            _ => {}
        }
    }

    fn poll_notifications(&mut self, ctx: &egui::Context) {
        while let Ok(pane_id) = self.notification_focus_rx.try_recv() {
            self.tabs.focus_pane(pane_id);
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
        let threshold = self
            .settings
            .notify_threshold_secs
            .map(std::time::Duration::from_secs);
        for task in self.tabs.poll_tasks(threshold, std::time::Instant::now()) {
            self.notify_task(task);
        }
    }

    fn notify_task(&self, task: notifications::TaskFinished) {
        let detail = task.detail.clone();
        notifications::show(
            task,
            detail,
            self.settings.focus_on_notification_click,
            self.notification_focus_tx.clone(),
        );
    }
}

fn tab_row(
    ui: &egui::Ui,
    title: &str,
    badge: Option<TaskBadge>,
    theme: &Theme,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    if let Some(badge) = badge {
        let color = if badge.is_failure() {
            theme.del()
        } else {
            theme.add()
        };
        job.append("● ", 0.0, text_format(ui, color));
    }
    job.append(title, 0.0, text_format(ui, ui.visuals().text_color()));
    job
}

fn text_format(ui: &egui::Ui, color: egui::Color32) -> egui::TextFormat {
    egui::TextFormat {
        font_id: egui::TextStyle::Body.resolve(ui.style()),
        color,
        ..Default::default()
    }
}

fn tab_label(title: &str) -> String {
    let title = title.trim();
    let Some(host_path) = title.split_once('@').map(|(_, rest)| rest) else {
        return title.to_owned();
    };
    let Some((_, path)) = host_path.split_once(':') else {
        return title.to_owned();
    };
    let path = path.trim();
    if path.is_empty() {
        title.to_owned()
    } else {
        path.to_owned()
    }
}

fn clip_title(title: &str, max_chars: usize) -> String {
    let count = title.chars().count();
    if count <= max_chars {
        return title.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = title.chars().skip(count - keep).collect();
    format!("…{tail}")
}
impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // The terminal paints its own background so it can fade to the desktop
        // when opacity is below 1. Keep fully opaque areas on the theme color
        // instead of eframe's translucent dark default.
        if self.settings.opacity < 1.0 {
            egui::Color32::TRANSPARENT.to_normalized_gamma_f32()
        } else {
            self.theme.background().to_normalized_gamma_f32()
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        self.apply_appearance(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            self.tabs.clear();
        }

        self.poll_chat(ctx);
        self.commit_agent_output();

        let permission_pending = permission_pending(self.chat.turn.as_ref());
        let pending_close = self.pending_close_pane.is_some();

        let terminal_focused = !self.chat_open
            && !self.settings_open
            && self.picker.is_none()
            && !permission_pending
            && !pending_close
            && self.tabs.active().is_some();
        let needs_clipboard = ctx.input(|input| {
            input.events.iter().any(is_clipboard_paste_shortcut)
                && !input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Paste(_)))
        });
        let clipboard_text = if needs_clipboard {
            match read_clipboard() {
                Ok(text) => Some(text),
                Err(err) => {
                    log::warn!("clipboard read failed: {err}");
                    None
                }
            }
        } else {
            None
        };
        ctx.input_mut(|input| {
            input.events = clipboard_shortcut_events(
                std::mem::take(&mut input.events),
                terminal_focused,
                clipboard_text,
            );
        });

        if !terminal_focused {
            self.pane_prefix = false;
        }
        if terminal_focused
            && !self.pane_prefix
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::D))
        {
            self.pane_prefix = true;
        } else if self.pane_prefix {
            self.pane_prefix = false;
            self.handle_pane_prefix(ctx);
        }

        let mut exit_agent = false;
        if (self.inline_agent_open || self.agent_conversation)
            && agent_pane_is_active(self.tabs.active_pane_id(), self.agent_pane)
            && !self.chat_open
            && !self.settings_open
            && !permission_pending
            && !pending_close
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            exit_agent = true;
            if self.chat.rx.is_some() {
                self.cancel_chat(ctx);
            }
            self.commit_agent_output();
            self.agent_conversation = false;
            self.inline_agent_open = false;
            self.agent_pane = None;
            ctx.request_repaint();
        }

        if terminal_focused
            && self.tabs.broadcast_active()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.tabs.set_broadcast(false);
        }

        if permission_pending {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.resolve_permission(PermissionDecision::Deny, ctx);
            }
        } else if !self.settings_open && !pending_close {
            if ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                    egui::Key::Enter,
                )
            }) {
                self.toggle_chat(ctx);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T)) {
                self.add_tab(ctx);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::W)) {
                if let Some(id) = self.tabs.active() {
                    if close_tab(ctx, &mut self.tabs, id) {
                        return;
                    }
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Delete)) {
                if let Some(id) = self.tabs.active() {
                    if close_tab(ctx, &mut self.tabs, id) {
                        return;
                    }
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::PageUp)) {
                self.tabs.select_relative(-1);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::PageDown)) {
                self.tabs.select_relative(1);
            }
        }

        self.poll_repo(ctx);
        self.poll_notifications(ctx);

        let events: Vec<_> = self.tabs.try_iter().take(256).collect();
        let theme = self.theme.clone();
        for (id, event) in events {
            match classify(&event) {
                // A shell can disappear while a long command is running; use its
                // exit status as the terminal-side fallback when no OSC marker
                // reached the event file.
                Action::ChildExited(code) => {
                    if let Some(pane) = self.tabs.pane_mut(id) {
                        pane.running = false;
                    }
                    let threshold = self
                        .settings
                        .notify_threshold_secs
                        .map(std::time::Duration::from_secs);
                    if let Some(task) =
                        self.tabs
                            .finish_task(id, code, std::time::Instant::now(), threshold)
                    {
                        self.notify_task(task);
                    }
                }
                action => {
                    if apply_action(action, ctx, id, &mut self.tabs, &theme) {
                        self.take_copy_commands(ctx);
                        return;
                    }
                }
            }
        }

        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for id in self.tabs.ids() {
                    let title = clip_title(self.tabs.title(id).unwrap_or("shell"), TAB_TITLE_CHARS);
                    let tab = ui.selectable_label(
                        self.tabs.active() == Some(id),
                        tab_row(ui, &title, self.tabs.badge(id), &self.theme),
                    );
                    if tab.clicked() {
                        self.tabs.set_active(id);
                    }
                    if tab.middle_clicked() {
                        close_tab(ctx, &mut self.tabs, id);
                    }
                    tab.surrender_focus();
                    if ui.small_button("×").clicked() {
                        close_tab(ctx, &mut self.tabs, id);
                    }
                }
                if ui.button("[+]").clicked() {
                    self.add_tab(ctx);
                }
                if self.tabs.broadcast_active() {
                    ui.label(egui::RichText::new("BROADCAST").small().color(theme.warn()));
                }
            });
        });

        if let Some(repo) = self.repo.clone().filter(|repo| repo.git.is_some()) {
            let (branch, changes) = show_repo_bar(ui, &repo, &self.theme);
            if branch {
                self.open_picker(ctx);
            }
            if changes {
                if let Some(id) = self.tabs.active() {
                    let state = self.changes.entry(id).or_default();
                    state.open = !state.open;
                }
            }
        }
        if self.settings.show_footer && ui.available_width() >= FOOTER_MIN_WIDTH {
            self.stats.refresh_if_due();
            self.show_footer(ui);
        }
        if self
            .tabs
            .active()
            .is_some_and(|id| self.changes.get(&id).is_some_and(|state| state.open))
        {
            self.show_changes(ui);
        }
        self.show_picker(ctx);
        self.show_close_pane_confirm(ctx);

        if self.settings_open {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(self.theme.background()))
                .show(ui, |_| {});
            self.show_settings(ctx);
            self.take_copy_commands(ctx);
            return;
        }

        self.show_permission(ctx);
        if self.chat_open {
            self.show_chat(ui);
        } else {
            let mut inline_question = None;
            let mut bang_draft = None;
            let agent_pane_active =
                agent_pane_is_active(self.tabs.active_pane_id(), self.agent_pane);
            let inline_lines = if agent_pane_active {
                self.inline_agent_lines()
            } else {
                Vec::new()
            };
            let agent_history = &self.agent_history;
            let agent_conversation = self.agent_conversation;
            let agent_output_committed = self.agent_output_committed;
            let selection_requires_shift = self.settings.selection_requires_shift;
            let terminal_font = self.terminal_font();
            let terminal_theme = self.theme.terminal_theme();
            let (cursor_style, cursor_blink) = self.terminal_cursor();
            let chat_open = self.chat_open;
            let settings_open = self.settings_open;
            let picker_open = self.picker.is_some();
            egui::CentralPanel::no_frame().show(ui, |ui| {
                let Some(tab) = self.tabs.active_tab_mut() else {
                    ui.centered_and_justified(|ui| {
                        ui.label("No tabs. Press Ctrl+T to open one.");
                    });
                    return;
                };
                let area = ui.available_rect_before_wrap();
                let count = tab.panes.len();
                if count == 0 {
                    return;
                }
                let active = tab.active_pane.min(count - 1);
                let split = tab.split;
                let broadcast = tab.broadcast;
                let mut clicked_pane = None;
                for index in 0..count {
                    let rect = pane_rect(area, split, index, count);
                    let focused = index == active;
                    let (before, rest) = tab.panes.split_at_mut(index);
                    let (pane, after) = rest.split_at_mut(1);
                    let pane = &mut pane[0];
                    let targets = if focused && broadcast {
                        before
                            .iter_mut()
                            .chain(after.iter_mut())
                            .map(|pane| &mut pane.backend)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        let mut terminal = TerminalView::new(ui, &mut pane.backend)
                            .set_focus(
                                focused
                                    && !chat_open
                                    && !settings_open
                                    && !picker_open
                                    && !permission_pending
                                    && !pending_close,
                            )
                            .set_size(rect.size())
                            .set_theme(terminal_theme.clone())
                            .set_font(terminal_font.clone())
                            .set_opacity(self.settings.opacity)
                            .set_cursor_style(cursor_style, cursor_blink)
                            .set_selection_requires_shift(selection_requires_shift)
                            .add_bindings(ctrl_backspace_bindings());
                        if focused {
                            terminal = terminal
                                .set_bang_submit(&mut inline_question)
                                .set_bang_draft(&mut bang_draft)
                                .set_agent_history(agent_history)
                                .set_inline_lines(&inline_lines)
                                .set_agent_conversation(agent_pane_active && agent_conversation)
                                .set_release_overlay(agent_pane_active && agent_output_committed)
                                .set_clear_draft(exit_agent)
                                .set_broadcast_targets(targets);
                        }
                        if ui.add(terminal).clicked() {
                            clicked_pane = Some(index);
                        }
                    });
                }
                if let Some(index) = clicked_pane {
                    tab.active_pane = index;
                }
            });

            if let Some(question) = inline_question {
                self.submit_inline_question(&question, ctx);
            }
        }
        self.show_copy_toast(ctx);
        self.take_copy_commands(ctx);
    }
}
fn agent_pane_is_active(active: Option<u64>, agent_pane: Option<u64>) -> bool {
    active.is_some() && active == agent_pane
}

fn pane_rect(area: egui::Rect, split: SplitAxis, index: usize, count: usize) -> egui::Rect {
    if count <= 1 {
        return area;
    }
    let gap = 2.0;
    let total_gap = gap * (count - 1) as f32;
    match split {
        SplitAxis::Vertical => {
            let width = ((area.width() - total_gap) / count as f32).max(1.0);
            let left = area.left() + index as f32 * (width + gap);
            egui::Rect::from_min_size(
                egui::pos2(left, area.top()),
                egui::vec2(width, area.height()),
            )
        }
        SplitAxis::Horizontal => {
            let height = ((area.height() - total_gap) / count as f32).max(1.0);
            let top = area.top() + index as f32 * (height + gap);
            egui::Rect::from_min_size(
                egui::pos2(area.left(), top),
                egui::vec2(area.width(), height),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{agent_pane_is_active, clip_title, tab_label};
    #[test]
    fn agent_mode_is_only_active_on_its_originating_pane() {
        assert!(agent_pane_is_active(Some(1), Some(1)));
        assert!(!agent_pane_is_active(Some(2), Some(1)));
        assert!(!agent_pane_is_active(None, None));
    }
    #[test]
    fn clip_title_keeps_short_text() {
        assert_eq!(clip_title("shell", 18), "shell");
    }

    #[test]
    fn clip_title_keeps_path_tail() {
        assert_eq!(clip_title("abcdefghijklmnopqrstuvwxyz", 4), "…xyz");
    }
    #[test]
    fn tab_label_keeps_path_after_user_host() {
        assert_eq!(
            tab_label("overlag@overlag-B550i-GAMING:~/Dev/Perso/repterm"),
            "~/Dev/Perso/repterm"
        );
    }

    #[test]
    fn tab_label_trims_space_after_colon() {
        assert_eq!(tab_label("overlag@host: /tmp"), "/tmp");
    }

    #[test]
    fn tab_label_keeps_plain_path() {
        assert_eq!(tab_label("~/Dev/Perso/repterm"), "~/Dev/Perso/repterm");
    }
}
