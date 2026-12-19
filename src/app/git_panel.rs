use super::titles::clip_title;
use super::App;
use crate::gitinfo::{
    branches, change_totals, checkout_command, diff_for, format_git_label, open_url, probe,
    BranchInfo, ChangedFile, RepoStatus,
};
use crate::theme::Theme;
use egui_term::BackendCommand;

const PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_DIFF_LINES: usize = 5000;

#[derive(Default)]
pub(super) struct ChangesState {
    pub(super) open: bool,
    selected_file: Option<(String, bool)>,
    diff_key: Option<DiffKey>,
    diff_lines: Option<Vec<String>>,
    diff_error: Option<String>,
}

pub(super) type DiffKey = (String, String, bool, u32, u32);

pub(super) struct Picker {
    query: String,
    branches: Option<Vec<BranchInfo>>,
    branches_error: Option<String>,
    selected: usize,
    focus: bool,
    /// `(pane id, at prompt)` captured when the picker opens, so typing in the
    /// picker does not count as input to the shell.
    prompt: Option<(u64, bool)>,
}

impl App {
    pub(super) fn poll_repo(&mut self, ctx: &egui::Context) {
        let ids = self.tabs.ids();
        self.changes.retain(|id, _| ids.contains(id));

        while let Ok((path, list)) = self.branch_rx.try_recv() {
            if branch_result_is_current(
                self.picker.is_some(),
                self.repo_path.as_deref(),
                path.as_str(),
            ) {
                if let Some(picker) = self.picker.as_mut() {
                    picker.branches = Some(list.clone());
                    picker.branches_error = None;
                }
            }
            if self.palette.open && self.palette.branches_path.as_deref() == Some(path.as_str()) {
                self.palette.branches = Some(list);
            }
        }
        while let Ok((id, key, lines)) = self.diff_rx.try_recv() {
            if let Some(state) = self.changes.get_mut(&id) {
                if diff_result_is_current(state.diff_key.as_ref(), &key) {
                    state.diff_lines = Some(lines);
                    state.diff_error = None;
                }
            }
        }
        while let Ok((path, status)) = self.probe_rx.try_recv() {
            self.probing = false;
            if probe_result_is_current(self.repo_path.as_deref(), path.as_str()) {
                self.repo = Some(status);
            }
        }
        let cwd = self.active_cwd();
        if cwd != self.repo_path {
            self.repo_path = cwd.clone();
            self.repo = None;
            self.last_probe = None;
            self.palette.branches = None;
            self.palette.branches_path = None;
        }
        // Git status is only useful while the window is visible and focused;
        // when hidden or unfocused, keep the last status and probe again on the
        // next focus repaint instead of waking the renderer every two seconds.
        if !super::window_active(ctx) {
            return;
        }
        let due = self
            .last_probe
            .map(|instant| instant.elapsed() >= PROBE_INTERVAL)
            .unwrap_or(true);
        if due {
            if let Some(path) = self.repo_path.clone() {
                self.spawn_probe(ctx, path);
            }
        }
        // An in-flight probe repaints from its worker when it finishes, so only
        // schedule the next poll when one is not already running.
        if !self.probing {
            match self.last_probe {
                Some(last) => {
                    let elapsed = last.elapsed();
                    if elapsed < PROBE_INTERVAL {
                        ctx.request_repaint_after(PROBE_INTERVAL - elapsed);
                    }
                }
                // No probe has run yet (no cwd when the window became active):
                // retry on the normal interval instead of stalling the poll.
                None => ctx.request_repaint_after(PROBE_INTERVAL),
            }
        }
    }
    pub(super) fn open_picker(&mut self, ctx: &egui::Context, prompt: Option<(u64, bool)>) {
        let Some(path) = self.repo_path.clone() else {
            return;
        };
        self.palette.open = false;
        self.history.palette.open = false;
        let prompt = prompt.or_else(|| {
            self.tabs.active_pane_id().map(|id| {
                let at_prompt = self.tabs.pane_at_prompt(id);
                (id, at_prompt)
            })
        });
        self.picker = Some(Picker {
            query: String::new(),
            branches: None,
            branches_error: None,
            selected: 0,
            focus: true,
            prompt,
        });
        let tx = self.branch_tx.clone();
        let repaint_ctx = ctx.clone();
        let submit = self.git_jobs.submit(move |_| {
            let list = branches(&path);
            let _ = tx.send((path, list));
            repaint_ctx.request_repaint();
        });
        if let Err(err) = submit {
            log::warn!("branch load not queued: {err}");
            if let Some(picker) = self.picker.as_mut() {
                picker.branches_error = Some(err.to_string());
            }
        }
    }

    /// Writes the same checkout command used by the branch picker. The command
    /// palette calls this too, so both entry points share one dispatch path.
    pub(super) fn checkout_branch(
        &mut self,
        branch: &BranchInfo,
        prompt: Option<(u64, bool)>,
        ctx: &egui::Context,
    ) {
        if branch.is_current {
            return;
        }
        let Some(pane_id) = self.tabs.active_pane_id() else {
            return;
        };
        // With prompt hooks a foreground process is detectable, so never inject
        // a checkout into it. Shells without hooks keep the old fallback. Use
        // the snapshot captured when the modal opened and only trust it for the
        // same pane, so typing in the palette/picker is not counted as input.
        if self.tabs.prompt_hooks_active(pane_id) && !snapshot_at_prompt(prompt, pane_id) {
            return;
        }
        if let Some(tab) = self.tabs.active_tab_mut() {
            tab.backend_mut()
                .process_command(BackendCommand::Write(checkout_command(branch).into_bytes()));
        }
        self.last_probe = None;
        ctx.request_repaint();
    }

    /// Toggles the uncommitted-changes panel for the active tab.
    pub(super) fn toggle_changes(&mut self) {
        if let Some(id) = self.tabs.active() {
            let state = self.changes.entry(id).or_default();
            state.open = !state.open;
        }
    }

    pub(super) fn show_picker(&mut self, ctx: &egui::Context) {
        let theme = self.theme.clone();
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let (esc, enter, up, down) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
            )
        });
        if esc {
            self.picker = None;
            return;
        }
        let mut chosen = None;
        egui::Window::new("Switch branch")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0])
            .fixed_size([360.0, 320.0])
            .show(ctx, |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut picker.query)
                        .hint_text("Search branches…")
                        .desired_width(f32::INFINITY),
                );
                if picker.focus {
                    edit.request_focus();
                    picker.focus = false;
                }
                if edit.changed() {
                    picker.selected = 0;
                }
                ui.separator();
                let Some(list) = picker.branches.as_ref() else {
                    if let Some(err) = &picker.branches_error {
                        ui.weak(format!("Could not load branches: {err}"));
                    } else {
                        ui.weak("Loading branches…");
                    }
                    return;
                };
                let matches: Vec<usize> = (0..list.len())
                    .filter(|&i| matches_query(&list[i].name, &picker.query))
                    .collect();
                if matches.is_empty() {
                    ui.weak("No matching branches");
                    return;
                }
                let moved = up || down;
                if up {
                    picker.selected = picker.selected.saturating_sub(1);
                }
                if down {
                    picker.selected += 1;
                }
                picker.selected = picker.selected.min(matches.len() - 1);
                if enter {
                    chosen = Some(matches[picker.selected]);
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (row, &i) in matches.iter().enumerate() {
                            let b = &list[i];
                            let resp = ui.selectable_label(
                                row == picker.selected,
                                branch_row(ui, b, &theme),
                            );
                            if moved && row == picker.selected {
                                resp.scroll_to_me(None);
                            }
                            if resp.clicked() {
                                chosen = Some(i);
                            }
                        }
                    });
            });
        if let Some(i) = chosen {
            let picker = self.picker.take();
            let Some(b) = picker.as_ref().and_then(|p| p.branches.as_ref()?.get(i)) else {
                return;
            };
            let prompt = picker.as_ref().and_then(|p| p.prompt);
            self.checkout_branch(b, prompt, ctx);
        }
    }

    pub(super) fn show_changes(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        let theme = self.theme.clone();
        let Some(id) = self.tabs.active() else {
            return;
        };
        let state = self.changes.entry(id).or_default();
        let files: Vec<ChangedFile> = self
            .repo
            .as_ref()
            .map(|r| r.changes.clone())
            .unwrap_or_default();
        let (count, added, removed) = change_totals(&files);
        let valid =
            |sel: &(String, bool)| files.iter().any(|f| f.path == sel.0 && f.staged == sel.1);
        if !state.selected_file.as_ref().is_some_and(valid) {
            state.selected_file = files.first().map(|f| (f.path.clone(), f.staged));
        }
        let selected = state
            .selected_file
            .as_ref()
            .and_then(|(p, s)| files.iter().find(|f| &f.path == p && f.staged == *s));
        let wanted = selected
            .zip(self.repo_path.as_ref())
            .map(|(f, repo)| (repo.clone(), f.path.clone(), f.staged, f.added, f.removed));
        if wanted != state.diff_key {
            state.diff_key = wanted.clone();
            state.diff_lines = None;
            state.diff_error = None;
            if let (Some(key), Some(file)) = (wanted, selected.cloned()) {
                let tx = self.diff_tx.clone();
                let repaint_ctx = ctx.clone();
                let submit = self.git_jobs.submit(move |_| {
                    let text = diff_for(&key.0, &file);
                    let lines = text
                        .lines()
                        .take(MAX_DIFF_LINES)
                        .map(str::to_owned)
                        .collect();
                    let _ = tx.send((id, key, lines));
                    repaint_ctx.request_repaint();
                });
                if let Err(err) = submit {
                    log::warn!("diff load not queued: {err}");
                    state.diff_error = Some(err.to_string());
                }
            }
        }

        let mut close = false;
        let mut pick = None;
        egui::Panel::right("changes")
            .default_size(360.0)
            .size_range(280.0..=560.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong("Uncommitted changes");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Close").clicked() {
                            close = true;
                        }
                    });
                });
                if count > 0 {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.weak(format!("{count} {}", files_noun(count)));
                        ui.colored_label(theme.add(), format!("+{added}"));
                        ui.colored_label(theme.del(), format!("−{removed}"));
                    });
                }
                ui.separator();
                if files.is_empty() {
                    ui.weak("Working tree clean");
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("files")
                    .max_height(ui.available_height() * 0.4)
                    .show(ui, |ui| {
                        for staged in [true, false] {
                            let group: Vec<&ChangedFile> =
                                files.iter().filter(|f| f.staged == staged).collect();
                            if group.is_empty() {
                                continue;
                            }
                            ui.weak(if staged { "Staged" } else { "Unstaged" });
                            for f in group {
                                let is_sel = state.selected_file.as_ref()
                                    == Some(&(f.path.clone(), f.staged));
                                if ui.selectable_label(is_sel, file_row(f, &theme)).clicked() {
                                    pick = Some((f.path.clone(), f.staged));
                                }
                            }
                        }
                    });
                ui.separator();
                if let Some(err) = &state.diff_error {
                    ui.weak(format!("Could not load diff: {err}"));
                } else {
                    match (&state.diff_lines, selected) {
                        (None, _) => {
                            ui.weak("Loading diff…");
                        }
                        (Some(lines), Some(f)) if lines.is_empty() => {
                            ui.weak(if f.status == '?' {
                                "Untracked file — no diff"
                            } else {
                                "No diff available"
                            });
                        }
                        (Some(lines), _) => {
                            let height = ui.text_style_height(&egui::TextStyle::Monospace);
                            egui::ScrollArea::both()
                                .id_salt("diff")
                                .auto_shrink([false, false])
                                .show_rows(ui, height, lines.len(), |ui, range| {
                                    for line in &lines[range] {
                                        let color = match classify_diff_line(line) {
                                            DiffLine::Add => theme.add(),
                                            DiffLine::Del => theme.del(),
                                            DiffLine::Meta => ui.visuals().weak_text_color(),
                                            DiffLine::Context => ui.visuals().text_color(),
                                        };
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(line).monospace().color(color),
                                            )
                                            .wrap_mode(egui::TextWrapMode::Extend),
                                        );
                                    }
                                });
                        }
                    }
                }
            });
        if pick.is_some() {
            state.selected_file = pick;
        }
        if close {
            state.open = false;
        }
    }

    fn spawn_probe(&mut self, ctx: &egui::Context, path: String) {
        if self.probing {
            return;
        }
        self.probing = true;
        self.last_probe = Some(std::time::Instant::now());
        let tx = self.probe_tx.clone();
        let repaint_ctx = ctx.clone();
        let submit = self.git_jobs.submit(move |_| {
            let status = probe(&path);
            let _ = tx.send((path, status));
            repaint_ctx.request_repaint();
        });
        if let Err(err) = submit {
            log::warn!("git probe not queued: {err}");
            self.probing = false;
        }
    }
}

/// Only a probe for the current directory may update the repo bar.
fn probe_result_is_current(current_path: Option<&str>, result_path: &str) -> bool {
    current_path == Some(result_path)
}

/// Branch results must match an open picker or palette for the same directory.
fn branch_result_is_current(
    picker_open: bool,
    current_path: Option<&str>,
    result_path: &str,
) -> bool {
    picker_open && current_path == Some(result_path)
}

/// Diff results are discarded once the selected file or repository changed.
fn diff_result_is_current(current_key: Option<&DiffKey>, result_key: &DiffKey) -> bool {
    current_key == Some(result_key)
}

#[derive(Debug, PartialEq, Eq)]
enum DiffLine {
    Add,
    Del,
    Meta,
    Context,
}

fn classify_diff_line(line: &str) -> DiffLine {
    const META: [&str; 8] = [
        "@@",
        "+++",
        "---",
        "diff ",
        "index ",
        "new file",
        "deleted file",
        "similarity",
    ];
    if META.iter().any(|p| line.starts_with(p)) {
        DiffLine::Meta
    } else if line.starts_with('+') {
        DiffLine::Add
    } else if line.starts_with('-') {
        DiffLine::Del
    } else {
        DiffLine::Context
    }
}

/// Whether the modal's open-time snapshot proves the given pane was idle.
/// Later keystrokes in the palette/picker must not invalidate it.
fn snapshot_at_prompt(prompt: Option<(u64, bool)>, pane_id: u64) -> bool {
    matches!(prompt, Some((id, true)) if id == pane_id)
}

fn matches_query(name: &str, query: &str) -> bool {
    let query = query.trim();
    query.is_empty() || name.to_lowercase().contains(&query.to_lowercase())
}

fn files_noun(count: usize) -> &'static str {
    if count == 1 {
        "file"
    } else {
        "files"
    }
}
fn text_format(ui: &egui::Ui, color: egui::Color32) -> egui::TextFormat {
    egui::TextFormat {
        font_id: egui::TextStyle::Body.resolve(ui.style()),
        color,
        ..Default::default()
    }
}

fn branch_row(ui: &egui::Ui, b: &BranchInfo, theme: &Theme) -> egui::text::LayoutJob {
    let normal = ui.visuals().text_color();
    let dim = ui.visuals().weak_text_color();
    let mut job = egui::text::LayoutJob::default();
    if b.is_current {
        job.append("● ", 0.0, text_format(ui, theme.add()));
    } else {
        job.append("   ", 0.0, text_format(ui, dim));
    }
    match b.name.split_once('/').filter(|_| b.is_remote) {
        Some((remote, rest)) => {
            job.append(&format!("{remote}/"), 0.0, text_format(ui, dim));
            job.append(rest, 0.0, text_format(ui, normal));
        }
        None => job.append(&b.name, 0.0, text_format(ui, normal)),
    }
    job
}

fn file_row(f: &ChangedFile, theme: &Theme) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::FontId::monospace(12.0);
    let mut part = |text: &str, color: egui::Color32| {
        job.append(
            text,
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color,
                ..Default::default()
            },
        );
    };
    let status_color = match f.status {
        'A' | '?' => theme.add(),
        'D' => theme.del(),
        _ => theme.warn(),
    };
    part(&format!("{} ", f.status), status_color);
    part(
        &clip_title(&f.path, 34),
        theme.foreground().linear_multiply(0.7),
    );
    if f.added > 0 || f.removed > 0 {
        part(&format!("  +{}", f.added), theme.add());
        part(&format!(" −{}", f.removed), theme.del());
    }
    job
}

fn chip(ui: &mut egui::Ui, job: egui::text::LayoutJob) -> egui::Response {
    ui.add(
        egui::Button::new(job)
            .fill(ui.visuals().widgets.inactive.weak_bg_fill)
            .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
            .corner_radius(10.0)
            .min_size(egui::vec2(0.0, 20.0)),
    )
}

/// Draws the git chip bar; returns (branch chip clicked, changes chip clicked).
pub(super) fn show_repo_bar(ui: &mut egui::Ui, repo: &RepoStatus, theme: &Theme) -> (bool, bool) {
    let mut clicks = (false, false);
    egui::Panel::top("git").show(ui, |ui| {
        ui.horizontal(|ui| {
            let text = ui.visuals().text_color();
            if let Some(git) = &repo.git {
                let mut job = egui::text::LayoutJob::default();
                job.append(
                    &format!("{} ▾", format_git_label(git)),
                    0.0,
                    text_format(ui, text),
                );
                clicks.0 = chip(ui, job).on_hover_text("Switch branch").clicked();
            }
            let (count, added, removed) = change_totals(&repo.changes);
            if count > 0 {
                let mut job = egui::text::LayoutJob::default();
                job.append(
                    &format!("{count} {} · ", files_noun(count)),
                    0.0,
                    text_format(ui, theme.warn()),
                );
                job.append(&format!("+{added} "), 0.0, text_format(ui, theme.add()));
                job.append(&format!("−{removed}"), 0.0, text_format(ui, theme.del()));
                clicks.1 = chip(ui, job).on_hover_text("View changes").clicked();
            }
            if let Some(pr) = &repo.pr {
                let label = format!("#{} {}", pr.number, pr.state.to_lowercase());
                if ui.link(label).on_hover_text(&pr.title).clicked() && !open_url(&pr.url) {
                    log::warn!("failed to open pull request");
                }
            }
        });
    });
    clicks
}

#[cfg(test)]
mod tests;
