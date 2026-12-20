use super::block_ui::BlockAction;
use super::titles::clip_title;
use super::App;
use crate::gitinfo::{branches, open_url, BranchInfo};
use crate::tabs::SplitAxis;
use crate::workflows::Workflow;

const PALETTE_HISTORY_LIMIT: usize = 20;
const COMMIT_MESSAGE_PROMPT: &str = "Generate a Conventional Commit message for the current changes. Return only the commit message, without code fences.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaletteSection {
    Commands,
    Workflows,
    Workspaces,
    Tabs,
    Git,
    Ai,
    Settings,
}

impl PaletteSection {
    const ALL: [Self; 7] = [
        Self::Commands,
        Self::Workflows,
        Self::Workspaces,
        Self::Tabs,
        Self::Git,
        Self::Ai,
        Self::Settings,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Commands => "Commands",
            Self::Workflows => "Workflows",
            Self::Workspaces => "Workspaces",
            Self::Tabs => "Tabs",
            Self::Git => "Git",
            Self::Ai => "AI",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Clone, Debug)]
enum PaletteAction {
    NewTab,
    ConnectSsh,
    CloseTab,
    SplitVertical,
    SplitHorizontal,
    ClosePane,
    ToggleChat,
    SelectTab(u64),
    SwitchWorkspace(String),
    CheckoutBranch(BranchInfo),
    OpenBranchPicker,
    ToggleChanges,
    OpenPullRequest(String),
    AskAi,
    ExplainLastError,
    GenerateCommitMessage,
    OpenSettings,
    OpenSystemPanel,
    ExplainCommandLocal,
    OpenPortsPanel,
    OpenContainerPanel,
    ToggleLogFollow,
    OpenProjectEnvironment,
    ToggleRecording,
    OpenWorkflow(Workflow),
}

#[derive(Clone, Debug)]
struct PaletteEntry {
    id: String,
    section: PaletteSection,
    label: String,
    hint: String,
    search: String,
    action: PaletteAction,
}

#[derive(Default)]
pub(super) struct PaletteState {
    pub(super) open: bool,
    query: String,
    focus: bool,
    selected: usize,
    pub(super) branches: Option<Vec<BranchInfo>>,
    pub(super) branches_path: Option<String>,
    /// `(pane id, at prompt)` captured when the palette opens, so typing in
    /// the palette does not count as input to the shell.
    prompt: Option<(u64, bool)>,
}

impl App {
    pub(super) fn open_palette(&mut self, ctx: &egui::Context, prompt: Option<(u64, bool)>) {
        if !self.palette_available() || self.workflow_preview.is_some() || self.project_env.open {
            return;
        }
        self.workflows = crate::workflows::load_all();
        if self.search.open {
            self.search.close();
        }
        self.picker = None;
        self.ssh_picker = None;
        self.history.palette.open = false;
        self.palette.open = true;
        self.palette.query.clear();
        self.palette.focus = true;
        self.palette.selected = 0;
        self.palette.branches = None;
        self.palette.branches_path = self.repo_path.clone();
        self.palette.prompt = prompt.or_else(|| {
            self.tabs.active_pane_id().map(|id| {
                let at_prompt = self.tabs.pane_at_prompt(id);
                (id, at_prompt)
            })
        });
        if let Some(path) = self.repo_path.clone() {
            let tx = self.branch_tx.clone();
            let repaint_ctx = ctx.clone();
            let submit = self.git_jobs.submit(move |_| {
                let list = branches(&path);
                let _ = tx.send((path, list));
                repaint_ctx.request_repaint();
            });
            if let Err(err) = submit {
                log::warn!("palette branch load not queued: {err}");
                self.palette.branches_path = None;
            }
        }
        ctx.request_repaint();
    }

    fn palette_entries(&self, query: &str) -> Vec<PaletteEntry> {
        let mut entries = Vec::new();
        let mut add = |id: &str,
                       section: PaletteSection,
                       label: String,
                       hint: &str,
                       search: &str,
                       action: PaletteAction| {
            entries.push(PaletteEntry {
                search: format!("{label} {search}"),
                id: id.to_owned(),
                section,
                label,
                hint: hint.to_owned(),
                action,
            });
        };

        add(
            "command.new-tab",
            PaletteSection::Commands,
            "New tab".to_owned(),
            "Ctrl+T",
            "new tab terminal shell",
            PaletteAction::NewTab,
        );
        add(
            "command.ssh-connect",
            PaletteSection::Commands,
            "Connect to SSH host…".to_owned(),
            "~/.ssh/config",
            "ssh remote server host connection",
            PaletteAction::ConnectSsh,
        );
        add(
            "command.close-tab",
            PaletteSection::Commands,
            "Close tab".to_owned(),
            "Ctrl+W",
            "close remove tab",
            PaletteAction::CloseTab,
        );
        add(
            "command.split-vertical",
            PaletteSection::Commands,
            "Split pane vertically".to_owned(),
            "Ctrl+D V",
            "split pane vertical side by side",
            PaletteAction::SplitVertical,
        );
        add(
            "command.split-horizontal",
            PaletteSection::Commands,
            "Split pane horizontally".to_owned(),
            "Ctrl+D H",
            "split pane horizontal stacked",
            PaletteAction::SplitHorizontal,
        );
        add(
            "command.close-pane",
            PaletteSection::Commands,
            "Close pane".to_owned(),
            "Ctrl+D X",
            "close pane",
            PaletteAction::ClosePane,
        );
        add(
            "command.toggle-chat",
            PaletteSection::Commands,
            "Toggle AI chat".to_owned(),
            "Ctrl+Shift+Enter",
            "toggle ai chat assistant terminal",
            PaletteAction::ToggleChat,
        );
        add(
            "command.system-panel",
            PaletteSection::Commands,
            "Linux processes and services…".to_owned(),
            "System panel",
            "linux process service systemd journal log monitor panel kill restart",
            PaletteAction::OpenSystemPanel,
        );
        add(
            "command.ports-panel",
            PaletteSection::Commands,
            "Listening ports…".to_owned(),
            "Ports panel",
            "linux listening ports sockets ss lsof network bind address url terminate process",
            PaletteAction::OpenPortsPanel,
        );
        add(
            "command.container-panel",
            PaletteSection::Commands,
            "Containers and Kubernetes…".to_owned(),
            "Workflow panel",
            "linux container docker podman kubernetes kube pod exec logs shell cluster namespace",
            PaletteAction::OpenContainerPanel,
        );
        add(
            "command.explain-local",
            PaletteSection::Commands,
            "Explain command locally…".to_owned(),
            "man / tldr",
            "command help explain man page manpage tldr flags offline local documentation",
            PaletteAction::ExplainCommandLocal,
        );
        add(
            "command.log-follow",
            PaletteSection::Commands,
            "Log follow filters…".to_owned(),
            "View-only filter",
            "log follow tail journalctl docker filter severity regex pause resume bookmark timestamps",
            PaletteAction::ToggleLogFollow,
        );
        add(
            "command.project-environment",
            PaletteSection::Commands,
            self.project_env_palette_label(),
            "direnv / mise / nix",
            "project environment env direnv envrc mise nix load",
            PaletteAction::OpenProjectEnvironment,
        );
        let recording_active = self.active_pane_recording();
        add(
            "command.recording-toggle",
            PaletteSection::Commands,
            if recording_active {
                "Stop recording active pane".to_owned()
            } else {
                "Start recording active pane".to_owned()
            },
            if recording_active {
                "Review and save"
            } else {
                "asciicast v2, local only"
            },
            "record recording asciicast cast terminal session pane capture save export",
            PaletteAction::ToggleRecording,
        );
        add(
            "command.api-key",
            PaletteSection::Commands,
            "Insert or update API key…".to_owned(),
            "Settings",
            "insert key api key model credentials settings",
            PaletteAction::OpenSettings,
        );

        for workflow in &self.workflows {
            let commands = workflow
                .steps
                .iter()
                .map(|step| step.cmd.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let search = format!(
                ">{} workflow {} {} {}",
                workflow.name, workflow.description, commands, workflow.name
            );
            add(
                &format!("workflow.{}", workflow.name),
                PaletteSection::Workflows,
                format!("Workflow: {}", workflow.name),
                if workflow.description.is_empty() {
                    "preview"
                } else {
                    &workflow.description
                },
                &search,
                PaletteAction::OpenWorkflow(workflow.clone()),
            );
        }

        let mut workspaces: Vec<String> = self.session.workspaces.keys().cloned().collect();
        if !workspaces.contains(&self.workspace) {
            workspaces.push(self.workspace.clone());
        }
        workspaces.sort();
        workspaces.dedup();
        for name in workspaces {
            let current = name == self.workspace;
            let label = if current {
                format!("✓ Workspace: {name}")
            } else {
                format!("Switch to workspace: {name}")
            };
            add(
                &format!("workspace.{name}"),
                PaletteSection::Workspaces,
                label,
                if current { "current" } else { "" },
                &format!("workspace {name}"),
                PaletteAction::SwitchWorkspace(name),
            );
        }
        let typed = query.trim();
        if !typed.is_empty()
            && !self.session.workspaces.contains_key(typed)
            && typed != self.workspace
            && crate::persistence::valid_workspace_name(typed).is_some()
        {
            let id = format!("new-workspace.{typed}");
            add(
                &id,
                PaletteSection::Workspaces,
                format!("Create workspace “{typed}”"),
                "Enter",
                &format!("create workspace {typed}"),
                PaletteAction::SwitchWorkspace(typed.to_owned()),
            );
        }

        for (index, id) in self.tabs.ids().into_iter().enumerate() {
            let title = self.tabs.title(id).unwrap_or("shell");
            let cwd = self
                .tabs
                .tab_cwd(id)
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default();
            let current = self.tabs.active() == Some(id);
            add(
                &format!("tab.{id}"),
                PaletteSection::Tabs,
                format!(
                    "{}Tab {}: {}",
                    if current { "✓ " } else { "" },
                    index + 1,
                    clip_title(title, 56)
                ),
                if current { "current" } else { "" },
                &format!("tab {title} {cwd}"),
                PaletteAction::SelectTab(id),
            );
        }

        if let Some(git) = self.repo.as_ref().and_then(|repo| repo.git.as_ref()) {
            add(
                "git.switch-branch",
                PaletteSection::Git,
                format!("Switch branch… (current: {})", git.branch),
                "Branch chip",
                &format!("git checkout branch {}", git.branch),
                PaletteAction::OpenBranchPicker,
            );
        }
        add(
            "git.changes",
            PaletteSection::Git,
            "Show uncommitted changes and diff".to_owned(),
            "Changes chip",
            "git diff changes staged unstaged status",
            PaletteAction::ToggleChanges,
        );
        if let Some(pr) = self.repo.as_ref().and_then(|repo| repo.pr.as_ref()) {
            add(
                "git.open-pr",
                PaletteSection::Git,
                format!("Open pull request #{}: {}", pr.number, pr.title),
                "Git bar",
                &format!("git pull request pr {} {}", pr.number, pr.title),
                PaletteAction::OpenPullRequest(pr.url.clone()),
            );
        }
        if let Some(branches) = &self.palette.branches {
            for branch in branches.iter().filter(|branch| !branch.is_current) {
                add(
                    &format!("git.branch.{}", branch.name),
                    PaletteSection::Git,
                    format!("Checkout branch: {}", branch.name),
                    "Branch picker",
                    &format!(
                        "git checkout branch {} {}",
                        branch.name,
                        if branch.is_remote { "remote" } else { "local" }
                    ),
                    PaletteAction::CheckoutBranch(branch.clone()),
                );
            }
        }

        add(
            "ai.ask",
            PaletteSection::Ai,
            "Ask AI…".to_owned(),
            "Ctrl+Shift+Enter",
            "ask ai chat assistant question",
            PaletteAction::AskAi,
        );
        add(
            "ai.explain-error",
            PaletteSection::Ai,
            "Explain last error".to_owned(),
            "Block toolbar",
            "ai explain last error failure fix",
            PaletteAction::ExplainLastError,
        );
        add(
            "ai.commit-message",
            PaletteSection::Ai,
            "Generate commit message".to_owned(),
            "AI chat",
            "ai generate commit message conventional commits",
            PaletteAction::GenerateCommitMessage,
        );

        add(
            "settings.open",
            PaletteSection::Settings,
            "Open settings".to_owned(),
            "AI chat → Settings",
            "settings preferences theme font model session",
            PaletteAction::OpenSettings,
        );

        entries
    }

    fn explain_last_error(&mut self, ctx: &egui::Context) {
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        let block_id = self.tabs.pane_mut(pane_id).and_then(|pane| {
            pane.blocks
                .iter()
                .rev()
                .find(|block| block.failed())
                .map(|block| block.id)
        });
        if let Some(id) = block_id {
            self.apply_block_action(pane_id, BlockAction::Explain(id), ctx);
        } else {
            if let Some(chat) = self.chat_mut() {
                chat.error = Some("No failed command to explain".to_owned());
            }
            self.open_chat(ctx);
        }
    }

    /// Both the palette and the keyboard shortcuts call this method, so a
    /// palette entry never carries its own copy of an action's behaviour.
    fn apply_palette_action(&mut self, action: PaletteAction, ctx: &egui::Context) {
        match action {
            PaletteAction::NewTab => self.add_tab(ctx),
            PaletteAction::ConnectSsh => self.open_ssh_picker(ctx),
            PaletteAction::CloseTab => {
                if let Some(id) = self.tabs.active() {
                    self.close_tab_and_chat(ctx, id);
                }
            }
            PaletteAction::SplitVertical => self.split_pane(ctx, SplitAxis::Vertical),
            PaletteAction::SplitHorizontal => self.split_pane(ctx, SplitAxis::Horizontal),
            PaletteAction::ClosePane => self.close_active_pane(ctx),
            PaletteAction::ToggleChat => self.toggle_chat(ctx),
            PaletteAction::SelectTab(id) => self.tabs.set_active(id),
            PaletteAction::SwitchWorkspace(name) => {
                self.switch_workspace(ctx, &name);
            }
            PaletteAction::CheckoutBranch(branch) => {
                // The branch list belongs to the repository it was loaded from.
                // Never inject a branch checkout into a different repository.
                if self.palette.branches_path == self.repo_path {
                    let prompt = self.palette.prompt;
                    self.checkout_branch(&branch, prompt, ctx);
                }
            }
            PaletteAction::OpenBranchPicker => {
                let prompt = self.palette.prompt;
                self.open_picker(ctx, prompt);
            }
            PaletteAction::ToggleChanges => self.toggle_changes(),
            PaletteAction::OpenPullRequest(url) => {
                if !open_url(&url) {
                    log::warn!("failed to open pull request");
                }
            }
            PaletteAction::AskAi => self.open_chat(ctx),
            PaletteAction::ExplainLastError => self.explain_last_error(ctx),
            PaletteAction::GenerateCommitMessage => {
                self.open_chat(ctx);
                if let Some(tab_id) = self.tabs.active() {
                    if self.chat_for_tab(tab_id).input.trim().is_empty() {
                        self.chat_for_tab_mut(tab_id).input = COMMIT_MESSAGE_PROMPT.to_owned();
                        self.send_chat(ctx, true);
                    }
                }
            }
            PaletteAction::OpenSettings => self.open_settings(ctx),
            PaletteAction::OpenSystemPanel => self.open_system_panel(ctx),
            PaletteAction::ExplainCommandLocal => self.open_command_explain(ctx),
            PaletteAction::OpenPortsPanel => self.open_ports_panel(ctx),
            PaletteAction::OpenContainerPanel => self.open_container_panel(ctx),
            PaletteAction::ToggleLogFollow => self.toggle_log_follow(ctx),
            PaletteAction::OpenProjectEnvironment => self.open_project_env(ctx),
            PaletteAction::ToggleRecording => self.toggle_active_recording(ctx),
            PaletteAction::OpenWorkflow(workflow) => {
                self.open_workflow_preview(workflow, None, ctx)
            }
        }
        ctx.request_repaint();
    }

    fn remember_palette_pick(&mut self, id: &str) {
        if !palette_history_id_allowed(id) {
            return;
        }
        remember_pick(&mut self.settings.palette_history, id);
        if let Err(err) = self.settings.save() {
            log::warn!("failed to save palette history: {err}");
        }
    }

    pub(super) fn show_palette(&mut self, ctx: &egui::Context) {
        if !self.palette.open {
            return;
        }
        if self.crash_snapshot.is_some()
            || self.settings_open
            || self.picker.is_some()
            || self.ssh_picker.is_some()
            || self.project_env.open
        {
            self.palette.open = false;
            return;
        }
        let (escape, enter, up, down) = ctx.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                input.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
            )
        });
        if escape {
            self.palette.open = false;
            return;
        }

        let entries = self.palette_entries(&self.palette.query);
        let history = self.settings.palette_history.clone();
        let visible = ranked_entries(&entries, &self.palette.query, &history);
        let mut selected = move_selection(self.palette.selected, visible.len(), up, down);
        let mut clicked = None;
        let mut query_changed = false;

        super::viewport::fit_fixed_window(
            egui::Window::new("Command palette")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0]),
            ctx,
            [620.0, 420.0],
        )
        .show(ctx, |ui| {
            egui::Panel::bottom("palette-footer")
                .frame(egui::Frame::NONE)
                .show_separator_line(false)
                .show(ui, |ui| {
                    ui.weak("Enter runs · ↑/↓ selects · Esc closes");
                });
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.palette.query)
                            .hint_text("Search commands, tabs, branches and AI actions…")
                            .desired_width(f32::INFINITY),
                    );
                    if self.palette.focus {
                        edit.request_focus();
                        self.palette.focus = false;
                    }
                    query_changed = edit.changed();
                    if query_changed {
                        selected = 0;
                    }
                    ui.separator();
                    if visible.is_empty() {
                        ui.weak("No matching action");
                    }
                    egui::ScrollArea::both()
                        .id_salt("palette-list")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (index, entry) in visible.iter().enumerate() {
                                if index == 0 || visible[index - 1].section != entry.section {
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(entry.section.label()).strong().small(),
                                    );
                                }
                                let response =
                                    ui.selectable_label(index == selected, palette_row(ui, entry));
                                if (up || down || query_changed) && index == selected {
                                    response.scroll_to_me(Some(egui::Align::Center));
                                }
                                if response.clicked() {
                                    selected = index;
                                    clicked = Some(entry.clone());
                                }
                            }
                        });
                });
        });

        let chosen = clicked.or_else(|| {
            (!query_changed && enter)
                .then(|| visible.get(selected).cloned())
                .flatten()
        });
        self.palette.selected = selected;
        if let Some(entry) = chosen {
            self.palette.open = false;
            self.remember_palette_pick(&entry.id);
            self.apply_palette_action(entry.action, ctx);
        }
    }
}

/// Branch ids embed a user-controlled branch name. Run them through the same
/// secret filter as other persisted text so a token-shaped branch name never
/// reaches `settings.json`.
fn palette_history_id_allowed(id: &str) -> bool {
    !id.starts_with("git.branch.") || !crate::persistence::contains_secret(id)
}

fn remember_pick(history: &mut Vec<String>, id: &str) {
    history.retain(|item| item != id);
    history.insert(0, id.to_owned());
    history.truncate(PALETTE_HISTORY_LIMIT);
}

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

/// Groups matches by section and orders each section by recent picks first,
/// then by fuzzy score. Removed or renamed actions simply disappear from the
/// history instead of breaking the palette.
fn ranked_entries(entries: &[PaletteEntry], query: &str, history: &[String]) -> Vec<PaletteEntry> {
    let mut ranked = Vec::new();
    for section in PaletteSection::ALL {
        let mut matches: Vec<(usize, i32, &PaletteEntry)> = entries
            .iter()
            .filter(|entry| entry.section == section)
            .filter_map(|entry| {
                fuzzy_score(&entry.search, query).map(|score| {
                    let recent = history
                        .iter()
                        .position(|id| id == &entry.id)
                        .unwrap_or(usize::MAX);
                    (recent, score, entry)
                })
            })
            .collect();
        // Stable sort: ties keep insertion order, so an empty query with no
        // history preselects the first entry ("New tab"), never "Close pane".
        matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
        ranked.extend(matches.into_iter().map(|(_, _, entry)| entry.clone()));
    }
    ranked
}

/// Case-insensitive subsequence match. Every whitespace-separated token must
/// match; contiguous characters and word starts score higher so "new tab"
/// ranks "New tab" above an incidental subsequence in a longer label.
fn fuzzy_score(haystack: &str, needle: &str) -> Option<i32> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Some(0);
    }
    let mut total = 0;
    for token in needle.split_whitespace() {
        total += fuzzy_token_score(haystack, token)?;
    }
    Some(total)
}

fn fuzzy_token_score(haystack: &str, needle: &str) -> Option<i32> {
    let hay: Vec<char> = haystack.chars().flat_map(char::to_lowercase).collect();
    let needle: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Some(0);
    }
    let mut cursor = 0;
    let mut last: Option<usize> = None;
    let mut score = 0;
    for wanted in needle {
        let mut found = None;
        while cursor < hay.len() {
            let at = cursor;
            cursor += 1;
            if hay[at] == wanted {
                found = Some(at);
                break;
            }
        }
        let at = found?;
        score += 10;
        if at == 0 || !hay[at - 1].is_alphanumeric() {
            score += 20;
        }
        if let Some(previous) = last {
            if at == previous + 1 {
                score += 15;
            } else {
                score -= (at - previous - 1).min(8) as i32;
            }
        }
        last = Some(at);
    }
    score -= (hay.len() / 20) as i32;
    Some(score)
}

fn palette_row(ui: &egui::Ui, entry: &PaletteEntry) -> egui::text::LayoutJob {
    let normal = ui.visuals().text_color();
    let dim = ui.visuals().weak_text_color();
    let mut job = egui::text::LayoutJob::default();
    job.append(&entry.label, 0.0, palette_text_format(ui, normal));
    if !entry.hint.is_empty() {
        job.append("   ", 0.0, palette_text_format(ui, dim));
        job.append(&entry.hint, 0.0, palette_text_format(ui, dim));
    }
    job
}

fn palette_text_format(ui: &egui::Ui, color: egui::Color32) -> egui::TextFormat {
    egui::TextFormat {
        font_id: egui::TextStyle::Body.resolve(ui.style()),
        color,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, section: PaletteSection, label: &str, search: &str) -> PaletteEntry {
        entry_with(id, section, label, search, PaletteAction::NewTab)
    }

    fn entry_with(
        id: &str,
        section: PaletteSection,
        label: &str,
        search: &str,
        action: PaletteAction,
    ) -> PaletteEntry {
        PaletteEntry {
            id: id.to_owned(),
            section,
            label: label.to_owned(),
            hint: String::new(),
            search: search.to_owned(),
            action,
        }
    }

    #[test]
    fn fuzzy_matching_is_case_insensitive_and_ordered() {
        assert!(fuzzy_score("New tab Ctrl+T", "nt").is_some());
        assert!(fuzzy_score("New tab Ctrl+T", "NEW TAB").is_some());
        assert!(fuzzy_score("git checkout branch feature", "git feature").is_some());
        assert!(fuzzy_score("Switch branch", "zzz").is_none());
        assert!(
            fuzzy_score("New tab", "newtab").unwrap()
                > fuzzy_score("New extra tab", "newtab").unwrap()
        );
    }

    #[test]
    fn recent_picks_rank_before_other_matches() {
        let entries = vec![
            entry(
                "command.new-tab",
                PaletteSection::Commands,
                "New tab",
                "new tab",
            ),
            entry(
                "command.new-window",
                PaletteSection::Commands,
                "New window",
                "new window",
            ),
        ];
        let ranked = ranked_entries(&entries, "new", &["command.new-window".to_owned()]);
        assert_eq!(ranked[0].id, "command.new-window");
    }

    #[test]
    fn empty_history_keeps_insertion_order() {
        let entries = vec![
            entry(
                "command.new-tab",
                PaletteSection::Commands,
                "New tab",
                "new tab",
            ),
            entry(
                "command.close-pane",
                PaletteSection::Commands,
                "Close pane",
                "close pane",
            ),
        ];
        let ranked = ranked_entries(&entries, "", &[]);
        assert_eq!(ranked[0].id, "command.new-tab");
    }

    #[test]
    fn typed_query_keeps_command_rows_first() {
        let entries = vec![
            entry(
                "command.new-tab",
                PaletteSection::Commands,
                "New tab",
                "new tab",
            ),
            entry_with(
                "new-workspace.tab",
                PaletteSection::Workspaces,
                "Create workspace “tab”",
                "create workspace tab",
                PaletteAction::SwitchWorkspace("tab".to_owned()),
            ),
        ];
        let ranked = ranked_entries(&entries, "tab", &[]);
        assert_eq!(ranked[0].id, "command.new-tab");
    }

    #[test]
    fn branch_history_ids_are_filtered_for_secrets() {
        assert!(palette_history_id_allowed("command.new-tab"));
        assert!(palette_history_id_allowed("git.branch.feature/login"));
        assert!(!palette_history_id_allowed("git.branch.AWS_SECRET"));
        assert!(!palette_history_id_allowed("git.branch.sk-feature"));
    }

    #[test]
    fn history_keeps_the_last_twenty_unique_picks() {
        let mut history = Vec::new();
        for index in 0..25 {
            remember_pick(&mut history, &format!("action.{index}"));
        }
        assert_eq!(history.len(), PALETTE_HISTORY_LIMIT);
        assert_eq!(history[0], "action.24");
        assert!(!history.contains(&"action.0".to_owned()));

        remember_pick(&mut history, "action.10");
        assert_eq!(history.len(), PALETTE_HISTORY_LIMIT);
        assert_eq!(history[0], "action.10");
        assert_eq!(history.iter().filter(|id| *id == "action.10").count(), 1);
    }

    #[test]
    fn selection_clamps_and_moves() {
        assert_eq!(move_selection(0, 3, false, true), 1);
        assert_eq!(move_selection(2, 3, false, true), 2);
        assert_eq!(move_selection(0, 3, true, false), 0);
        assert_eq!(move_selection(2, 3, true, false), 1);
        assert_eq!(move_selection(9, 3, true, false), 1);
        assert_eq!(move_selection(0, 0, false, true), 0);
    }
}
