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

use crate::events::classify;
use crate::gitinfo::{expand_home, BranchInfo, RepoStatus};
use crate::llm::new_session_id;
use crate::session::SessionStats;
use crate::settings::Settings;
use crate::tabs::Tabs;
use crate::tools::PermissionKey;
use egui_term::TerminalView;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;

use footer::FOOTER_MIN_WIDTH;
use git_panel::{show_repo_bar, ChangesState, DiffKey, Picker};
use keymap::{
    apply_action, clipboard_shortcut_events, close_tab, ctrl_backspace_bindings,
    is_clipboard_paste_shortcut, read_clipboard,
};
use settings::SettingsForm;
use tools_turn::permission_pending;

const TAB_TITLE_CHARS: usize = 32;

pub(super) const ADD_COLOR: egui::Color32 = egui::Color32::from_rgb(0x5f, 0xb8, 0x6a);
pub(super) const DEL_COLOR: egui::Color32 = egui::Color32::from_rgb(0xe0, 0x6c, 0x6c);
pub(super) const WARN_COLOR: egui::Color32 = egui::Color32::from_rgb(0xd9, 0xa4, 0x41);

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
    settings_open: bool,
    settings_form: SettingsForm,
    settings_include_terminal: bool,
    settings_send_session_id: bool,
    settings_selection_shift: bool,
    settings_show_footer: bool,
    settings_save_error: Option<String>,
    session_id: String,
    inline_agent_open: bool,
    agent_conversation: bool,
    agent_tab: Option<u64>,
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
}
impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let mut tabs = Tabs::new();
        tabs.add(&cc.egui_ctx)?;
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        let (branch_tx, branch_rx) = std::sync::mpsc::channel();
        let (diff_tx, diff_rx) = std::sync::mpsc::channel();
        let settings = crate::settings::load();
        Ok(Self {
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
            settings_open: false,
            settings_form: SettingsForm::from_settings(&settings),
            settings_include_terminal: settings.include_terminal_context,
            settings_send_session_id: settings.send_session_id,
            settings_selection_shift: settings.selection_requires_shift,
            settings_show_footer: settings.show_footer,
            settings_save_error: None,
            session_id: new_session_id(),
            inline_agent_open: false,
            agent_conversation: false,
            agent_tab: None,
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
        })
    }
    fn add_tab(&mut self, ctx: &egui::Context) {
        if let Err(err) = self.tabs.add(ctx) {
            log::error!("failed to add tab: {err}");
        }
    }
    fn active_cwd(&self) -> Option<String> {
        let id = self.tabs.active()?;
        let title = self.tabs.title(id)?;
        expand_home(title, std::env::var("HOME").ok().as_deref())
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
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        if ctx.input(|i| i.viewport().close_requested()) {
            self.tabs.clear();
        }

        self.poll_chat(ctx);
        self.commit_agent_output();

        let permission_pending = permission_pending(self.chat.turn.as_ref());

        let terminal_focused = !self.chat_open
            && !self.settings_open
            && self.picker.is_none()
            && !permission_pending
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

        let mut exit_agent = false;
        if (self.inline_agent_open || self.agent_conversation)
            && agent_tab_is_active(self.tabs.active(), self.agent_tab)
            && !self.chat_open
            && !self.settings_open
            && !permission_pending
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            exit_agent = true;
            if self.chat.rx.is_some() {
                self.cancel_chat(ctx);
            }
            self.commit_agent_output();
            self.agent_conversation = false;
            self.inline_agent_open = false;
            self.agent_tab = None;
            ctx.request_repaint();
        }

        if permission_pending {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.resolve_permission(PermissionDecision::Deny, ctx);
            }
        } else if !self.settings_open {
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

        let events: Vec<_> = self.tabs.try_iter().take(256).collect();
        for (id, event) in events {
            if apply_action(classify(&event), ctx, id, &mut self.tabs) {
                self.take_copy_commands(ctx);
                return;
            }
        }

        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for id in self.tabs.ids() {
                    let title = clip_title(self.tabs.title(id).unwrap_or("shell"), TAB_TITLE_CHARS);
                    let tab = ui.selectable_label(self.tabs.active() == Some(id), title);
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
            });
        });

        if let Some(repo) = self.repo.clone().filter(|repo| repo.git.is_some()) {
            let (branch, changes) = show_repo_bar(ui, &repo);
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

        if self.settings_open {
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
            let agent_tab_active = agent_tab_is_active(self.tabs.active(), self.agent_tab);
            let inline_lines = if agent_tab_active {
                self.inline_agent_lines()
            } else {
                Vec::new()
            };
            egui::CentralPanel::default().show(ui, |ui| {
                if let Some(tab) = self.tabs.active_tab_mut() {
                    let size = ui.available_size();
                    let terminal = TerminalView::new(ui, tab.backend_mut())
                        .set_focus(
                            !self.chat_open
                                && !self.settings_open
                                && self.picker.is_none()
                                && !permission_pending,
                        )
                        .set_size(size)
                        .set_bang_submit(&mut inline_question)
                        .set_bang_draft(&mut bang_draft)
                        .set_agent_history(&self.agent_history)
                        .set_inline_lines(&inline_lines)
                        .set_agent_conversation(agent_tab_active && self.agent_conversation)
                        .set_release_overlay(agent_tab_active && self.agent_output_committed)
                        .set_clear_draft(exit_agent)
                        .set_selection_requires_shift(self.settings.selection_requires_shift)
                        .add_bindings(ctrl_backspace_bindings());
                    ui.add(terminal);
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.label("No tabs. Press Ctrl+T to open one.");
                    });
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
fn agent_tab_is_active(active: Option<u64>, agent_tab: Option<u64>) -> bool {
    active.is_some() && active == agent_tab
}

#[cfg(test)]
mod tests {
    use super::{agent_tab_is_active, clip_title, tab_label};
    #[test]
    fn agent_mode_is_only_active_on_its_originating_tab() {
        assert!(agent_tab_is_active(Some(1), Some(1)));
        assert!(!agent_tab_is_active(Some(2), Some(1)));
        assert!(!agent_tab_is_active(None, None));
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
