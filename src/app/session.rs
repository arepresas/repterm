use super::titles::{pane_cwd_from_title, safe_title};
use super::App;
use crate::persistence::{self, PaneSnapshot, TabSnapshot, Workspace};

const SESSION_AUTOSAVE: std::time::Duration = std::time::Duration::from_secs(10);

impl App {
    fn snapshot_workspace(&self) -> Workspace {
        let home = std::env::var("HOME").ok();
        let ids = self.tabs.ids();
        let active_tab = self
            .tabs
            .active()
            .and_then(|id| ids.iter().position(|candidate| *candidate == id))
            .unwrap_or(0);
        let mut tabs = Vec::new();
        for id in ids {
            let Some(tab) = self.tabs.tab(id) else {
                continue;
            };
            let mut panes = Vec::new();
            let mut primary_cwd = None;
            for (index, pane) in tab.panes.iter().enumerate() {
                let safe = |path: &std::path::PathBuf| {
                    path.is_dir() && !persistence::contains_secret(&path.to_string_lossy())
                };
                let cwd = if pane.remote.is_some() {
                    None
                } else {
                    pane_cwd_from_title(&pane.title, home.as_deref())
                        .filter(safe)
                        .or_else(|| pane.cwd.clone().filter(safe))
                        .map(|path| path.to_string_lossy().into_owned())
                };
                if index == tab.active_pane {
                    primary_cwd = cwd.clone();
                }
                panes.push(PaneSnapshot {
                    cwd,
                    title: safe_title(&pane.title),
                    remote: pane.remote.clone(),
                    live_session: pane.live_session.clone(),
                    bookmarks: pane.blocks.bookmarks().cloned().collect(),
                });
            }
            tabs.push(TabSnapshot {
                cwd: primary_cwd,
                title: safe_title(tab.title()),
                panes,
                layout: tab.layout.clone(),
                active_pane: tab.active_pane,
            });
        }
        Workspace { tabs, active_tab }
    }

    fn store_current_workspace(&mut self) {
        let workspace = self.snapshot_workspace();
        self.session
            .workspaces
            .insert(self.workspace.clone(), workspace);
        self.session.active_workspace = self.workspace.clone();
    }

    /// Acquires the lifetime lock lazily so enabling "Remember session" in the
    /// settings dialog also starts persisting. A busy lock means another
    /// instance owns this workspace, so autosave stays paused.
    fn acquire_instance_lock(&mut self) -> bool {
        if self.instance_lock.is_some() {
            return true;
        }
        if !self.settings.remember_session {
            return false;
        }
        self.acquire_instance_lock_for(&self.workspace.clone())
    }

    fn acquire_instance_lock_for(&mut self, workspace: &str) -> bool {
        match persistence::lock_workspace(workspace) {
            Ok(Some(lock)) => {
                self.instance_lock = Some(lock);
                self.lock_notice = None;
                true
            }
            Ok(None) => {
                log::warn!(
                    "workspace {workspace} is open in another repterm instance; session autosave is paused"
                );
                self.lock_notice = Some(workspace.to_owned());
                false
            }
            Err(err) => {
                log::warn!("failed to lock session workspace: {err}");
                false
            }
        }
    }

    pub(super) fn write_session(&mut self, clean_exit: bool) {
        let remember = self
            .settings_snapshot
            .as_ref()
            .map_or(self.settings.remember_session, |saved| {
                saved.remember_session
            });
        self.store_current_workspace();
        if !remember {
            return;
        }
        self.acquire_instance_lock();
        if self.instance_lock.is_none() {
            return;
        }
        self.session
            .clean
            .insert(self.workspace.clone(), clean_exit);
        let Some(workspace) = self.session.workspaces.get(&self.workspace) else {
            return;
        };
        if let Err(err) = persistence::save_workspace(&self.workspace, workspace, clean_exit) {
            log::warn!("failed to save session: {err}");
        }
    }

    pub(super) fn autosave_session(&mut self, ctx: &egui::Context) {
        let remember = self
            .settings_snapshot
            .as_ref()
            .map_or(self.settings.remember_session, |saved| {
                saved.remember_session
            });
        if !remember || self.crash_snapshot.is_some() || self.exit_saved {
            return;
        }
        let now = std::time::Instant::now();
        if let Some(last) = self.last_autosave {
            let elapsed = now.duration_since(last);
            if elapsed < SESSION_AUTOSAVE {
                ctx.request_repaint_after(SESSION_AUTOSAVE - elapsed);
                return;
            }
        }
        self.last_autosave = Some(now);
        self.write_session(false);
        ctx.request_repaint_after(SESSION_AUTOSAVE);
    }

    pub(super) fn restore_workspace(&mut self, ctx: &egui::Context, name: &str) -> bool {
        let target = self
            .session
            .workspaces
            .get(name)
            .cloned()
            .unwrap_or_default();
        let owned = self.instance_lock.is_some();
        // Never adopt another instance's live sessions, and close detached
        // ones before restore drops their metadata when the feature is off.
        if owned && !self.settings.live_sessions {
            crate::tabs::kill_live_sessions_in_workspace(&target);
        }
        self.tabs.set_live_sessions(
            self.settings.live_sessions && self.settings.remember_session && owned,
        );
        let prompt_hooks = self.prompt_hooks_enabled();
        if let Err(err) = self.tabs.restore(ctx, &target, prompt_hooks) {
            log::error!("failed to restore workspace {name}: {err}");
            ctx.request_repaint();
            return false;
        }
        self.append_live_session_notices();
        self.workspace = name.to_owned();
        self.session.active_workspace = name.to_owned();
        if self.settings.remember_session {
            if let Err(err) = persistence::set_active_workspace(name) {
                log::warn!("failed to save active workspace: {err}");
            }
        }
        let old_chats = self.chats.ids();
        for id in old_chats {
            self.cancel_chat_for_tab(id, ctx);
        }
        self.chats.clear();
        self.ensure_chats();
        self.agent_pane = None;
        self.inline_agent_open = false;
        self.agent_conversation = false;
        self.agent_output_committed = false;
        self.agent_typed.clear();
        self.last_probe = None;
        self.changes.clear();
        self.last_autosave = None;
        ctx.request_repaint();
        true
    }

    pub(super) fn append_live_session_notices(&mut self) {
        let notices = self.tabs.take_live_session_notices();
        if notices.is_empty() {
            return;
        }
        let warning = notices.join("\n");
        match &mut self.session_warning {
            Some(existing) => {
                existing.push('\n');
                existing.push_str(&warning);
            }
            None => self.session_warning = Some(warning),
        }
    }

    pub(super) fn switch_workspace(&mut self, ctx: &egui::Context, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || name == self.workspace || self.crash_snapshot.is_some() {
            return true;
        }
        // Persist the workspace being left as a clean snapshot, then move the
        // lock to the target before restoring its live sessions.
        self.write_session(true);
        self.instance_lock = None;
        self.acquire_instance_lock_for(name);
        if !self.restore_workspace(ctx, name) {
            log::error!("failed to switch to workspace {name}");
            self.instance_lock = None;
            self.acquire_instance_lock();
            return false;
        }
        true
    }

    pub(super) fn show_lock_notice(&mut self, ui: &mut egui::Ui) {
        let Some(name) = self.lock_notice.clone() else {
            return;
        };
        ui.horizontal(|ui| {
            ui.weak(format!(
                "Workspace {name} is open in another instance; changes will not be saved."
            ));
            if ui.small_button("Dismiss").clicked() {
                self.lock_notice = None;
            }
        });
    }

    pub(super) fn show_session_notice(&mut self, ui: &mut egui::Ui) {
        let Some(message) = self.session_warning.clone() else {
            return;
        };
        let warn = self.theme.warn();
        let mut dismiss = false;
        egui::Panel::top("session-load-warning").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(warn, "Saved session warning:");
                ui.label(&message);
                if ui.small_button("Dismiss").clicked() {
                    dismiss = true;
                }
            });
        });
        if dismiss {
            self.session_warning = None;
        }
    }

    pub(super) fn show_crash_banner(&mut self, ui: &mut egui::Ui) {
        let Some(snapshot) = self.crash_snapshot.as_ref() else {
            return;
        };
        let workspace_count = snapshot.workspaces.len();
        let tab_count: usize = snapshot
            .workspaces
            .values()
            .map(|workspace| workspace.tabs.len())
            .sum();
        let mut restore = false;
        let mut discard = false;
        let restore_failed = self.restore_failed;
        egui::Panel::top("crash-recovery").show(ui, |ui| {
            ui.horizontal(|ui| {
                if restore_failed {
                    ui.colored_label(
                        self.theme.warn(),
                        "Previous session could not be restored.",
                    );
                    ui.label(format!(
                        "{tab_count} tab(s) in {workspace_count} workspace(s). The saved layout was kept; retry or discard it."
                    ));
                } else {
                    ui.colored_label(self.theme.warn(), "Previous session crashed.");
                    ui.label(format!(
                        "{tab_count} tab(s) in {workspace_count} workspace(s). Saved commands are not re-run."
                    ));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Discard").clicked() {
                        discard = true;
                    }
                    if ui.button("Restore").clicked() {
                        restore = true;
                    }
                });
            });
        });
        if restore {
            if let Some(state) = self.crash_snapshot.clone() {
                let name = if state.workspaces.contains_key(&self.workspace) {
                    self.workspace.clone()
                } else {
                    state.active_workspace.clone()
                };
                self.instance_lock = None;
                self.acquire_instance_lock_for(&name);
                let previous = std::mem::replace(&mut self.session, state);
                if self.restore_workspace(ui.ctx(), &name) {
                    self.crash_snapshot = None;
                    self.restore_failed = false;
                } else {
                    // Leave the crash snapshot in place so the user can retry.
                    self.session = previous;
                    self.instance_lock = None;
                    self.acquire_instance_lock();
                }
            }
        } else if discard {
            if let Some(workspace) = self.session.workspaces.remove(&self.workspace) {
                crate::tabs::kill_live_sessions_in_workspace(&workspace);
            }
            self.crash_snapshot = None;
            self.restore_failed = false;
            self.session.clean.remove(&self.workspace);
            self.session.active_workspace = self.workspace.clone();
            self.write_session(false);
            self.last_autosave = Some(std::time::Instant::now());
            ui.ctx().request_repaint();
        }
    }
}
