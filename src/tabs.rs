use crate::shell::{history_setup_command, resolve_shell, shell_args};
use egui_term::{BackendCommand, BackendSettings, PtyEvent, TerminalBackend};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

/// v1 keeps one split direction per tab and divides it into equal panes.
/// Mixed vertical/horizontal trees and drag-resizing are deferred. Layouts are
/// process-local until the separate workspace/session-restore work lands.
// TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
#[allow(dead_code)]
pub const MAX_PANES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
#[allow(dead_code)]
pub enum SplitAxis {
    /// Panes side by side, with a vertical divider.
    Vertical,
    /// Panes stacked, with a horizontal divider.
    Horizontal,
}

pub struct Pane {
    pub backend: TerminalBackend,
    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub title: String,
    pub running: bool,
}

pub struct Tab {
    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub panes: Vec<Pane>,
    pub active_pane: usize,
    pub split: SplitAxis,
    pub broadcast: bool,
}

pub struct Tabs {
    entries: BTreeMap<u64, Tab>,
    active: Option<u64>,
    next_id: u64,
    sender: Sender<(u64, PtyEvent)>,
    events: Receiver<(u64, PtyEvent)>,
}

impl Tabs {
    pub fn new() -> Self {
        let (sender, events) = mpsc::channel();
        Self {
            entries: BTreeMap::new(),
            active: None,
            next_id: 0,
            sender,
            events,
        }
    }

    fn spawn_pane(
        &mut self,
        ctx: &egui::Context,
        working_directory: Option<PathBuf>,
    ) -> Result<Pane, Box<dyn std::error::Error + Send + Sync>> {
        let id = self.next_id;
        let shell = resolve_shell(std::env::var("SHELL").ok().as_deref());
        let backend = TerminalBackend::new(
            id,
            ctx.clone(),
            self.sender.clone(),
            BackendSettings {
                args: shell_args(&shell),
                shell: shell.clone(),
                working_directory,
            },
        )
        .map_err(|err| {
            Box::new(std::io::Error::new(
                err.kind(),
                format!("failed to spawn terminal backend: {err}"),
            )) as Box<dyn std::error::Error + Send + Sync>
        })?;

        self.next_id += 1;
        let mut pane = Pane {
            backend,
            title: format!("shell {id}"),
            running: true,
        };
        if let Some(setup) = history_setup_command(&shell) {
            pane.backend
                .process_command(BackendCommand::Write(setup.into_bytes()));
        }
        Ok(pane)
    }

    pub fn add(
        &mut self,
        ctx: &egui::Context,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        let pane = self.spawn_pane(ctx, None)?;
        let id = pane.backend.id;
        self.entries.insert(
            id,
            Tab {
                panes: vec![pane],
                active_pane: 0,
                split: SplitAxis::Vertical,
                broadcast: false,
            },
        );
        self.active = Some(id);
        Ok(id)
    }

    /// Adds a pane to the active tab. The new pane starts in the active pane's
    /// directory and inherits its title until the shell reports an OSC title.
    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn split(
        &mut self,
        ctx: &egui::Context,
        axis: SplitAxis,
        working_directory: Option<PathBuf>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let Some(tab_id) = self.active else {
            return Ok(false);
        };
        let Some(tab) = self.entries.get(&tab_id) else {
            return Ok(false);
        };
        if tab.panes.len() >= MAX_PANES {
            return Ok(false);
        }
        let title = tab
            .panes
            .get(tab.active_pane)
            .map(|pane| pane.title.clone())
            .unwrap_or_else(|| format!("shell {}", self.next_id));

        let mut pane = self.spawn_pane(ctx, working_directory)?;
        pane.title = title;
        let tab = self
            .entries
            .get_mut(&tab_id)
            .expect("active tab disappeared");
        tab.panes.push(pane);
        tab.active_pane = tab.panes.len() - 1;
        tab.split = axis;
        Ok(true)
    }

    pub fn remove(&mut self, id: u64) {
        self.entries.remove(&id);
        self.active = select_active_after_removal(&self.ids(), id, self.active);
    }

    /// Removes one pane. The tab is removed when its last pane closes.
    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn close_pane(&mut self, pane_id: u64) {
        let Some(tab_id) = self.tab_for_pane(pane_id) else {
            return;
        };
        let remove_tab = {
            let Some(tab) = self.entries.get_mut(&tab_id) else {
                return;
            };
            let Some(index) = tab.panes.iter().position(|pane| pane.backend.id == pane_id) else {
                return;
            };
            if tab.panes.len() == 1 {
                true
            } else {
                tab.panes.remove(index);
                if index < tab.active_pane {
                    tab.active_pane -= 1;
                }
                if tab.active_pane >= tab.panes.len() {
                    tab.active_pane = tab.panes.len() - 1;
                }
                false
            }
        };
        if remove_tab {
            self.entries.remove(&tab_id);
            self.active = select_active_after_removal(&self.ids(), tab_id, self.active);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.active = None;
    }

    pub fn ids(&self) -> Vec<u64> {
        self.entries.keys().copied().collect()
    }

    pub fn active(&self) -> Option<u64> {
        self.active
    }

    pub fn set_active(&mut self, id: u64) {
        if self.entries.contains_key(&id) {
            self.active = Some(id);
        }
    }

    pub fn select_relative(&mut self, delta: isize) {
        self.active = select_relative(&self.ids(), self.active, delta);
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn select_pane_relative(&mut self, delta: isize) {
        let Some(tab) = self.active.and_then(|id| self.entries.get_mut(&id)) else {
            return;
        };
        if let Some(index) = select_pane_index(tab.panes.len(), tab.active_pane, delta) {
            tab.active_pane = index;
        }
    }

    pub fn title(&self, id: u64) -> Option<&str> {
        self.entries.get(&id).map(Tab::title)
    }

    /// Returns whether the updated pane is the visible one, so the caller can
    /// keep the OS window title in sync without background panes clobbering it.
    pub fn set_pane_title(&mut self, pane_id: u64, title: String) -> bool {
        let Some(tab_id) = self.tab_for_pane(pane_id) else {
            return false;
        };
        let active_tab = self.active == Some(tab_id);
        let Some(tab) = self.entries.get_mut(&tab_id) else {
            return false;
        };
        let Some(index) = tab.panes.iter().position(|pane| pane.backend.id == pane_id) else {
            return false;
        };
        tab.panes[index].title = title;
        active_tab && tab.active_pane == index
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn mark_pane_exited(&mut self, pane_id: u64) {
        if let Some(pane) = self.pane_mut(pane_id) {
            pane.running = false;
        }
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn pane_running(&self, pane_id: u64) -> Option<bool> {
        self.pane(pane_id).map(|pane| pane.running)
    }

    pub fn tab_for_pane(&self, pane_id: u64) -> Option<u64> {
        self.entries.iter().find_map(|(id, tab)| {
            tab.panes
                .iter()
                .any(|pane| pane.backend.id == pane_id)
                .then_some(*id)
        })
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn pane(&self, pane_id: u64) -> Option<&Pane> {
        self.entries
            .values()
            .flat_map(|tab| tab.panes.iter())
            .find(|pane| pane.backend.id == pane_id)
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn pane_mut(&mut self, pane_id: u64) -> Option<&mut Pane> {
        self.entries
            .values_mut()
            .flat_map(|tab| tab.panes.iter_mut())
            .find(|pane| pane.backend.id == pane_id)
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn active_pane_id(&self) -> Option<u64> {
        self.active_tab()
            .map(|tab| tab.panes[tab.active_pane].backend.id)
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn pane_position(&self) -> Option<(usize, usize)> {
        let tab = self.active_tab()?;
        Some((tab.active_pane + 1, tab.panes.len()))
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn toggle_broadcast(&mut self) -> bool {
        let Some(tab) = self.active.and_then(|id| self.entries.get_mut(&id)) else {
            return false;
        };
        tab.broadcast = !tab.broadcast;
        tab.broadcast
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn set_broadcast(&mut self, enabled: bool) {
        if let Some(tab) = self.active.and_then(|id| self.entries.get_mut(&id)) {
            tab.broadcast = enabled;
        }
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn broadcast_active(&self) -> bool {
        self.active_tab().is_some_and(|tab| tab.broadcast)
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.entries.get(&id))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.active.and_then(|id| self.entries.get_mut(&id))
    }

    /// Compat: old code addressed tabs by id with a direct backend field.
    /// New model keys tabs by first pane id; panes have their own ids.
    /// Accepts either a tab id or any pane id in that tab.
    pub fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        if self.entries.contains_key(&id) {
            return self.entries.get_mut(&id);
        }
        let tab_id = self.tab_for_pane(id)?;
        self.entries.get_mut(&tab_id)
    }

    /// Compat: sets visible title (active pane) for tab ids,
    /// exact pane title for pane ids.
    pub fn set_title(&mut self, id: u64, title: String) {
        if let Some(tab) = self.entries.get_mut(&id) {
            let active = tab.active_pane;
            if let Some(pane) = tab.panes.get_mut(active) {
                pane.title = title;
            }
            return;
        }
        self.set_pane_title(id, title);
    }

    // TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
    #[allow(dead_code)]
    pub fn active_pane_mut(&mut self) -> Option<&mut Pane> {
        let tab = self.active.and_then(|id| self.entries.get_mut(&id))?;
        tab.panes.get_mut(tab.active_pane)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn try_iter(&self) -> impl Iterator<Item = (u64, PtyEvent)> + '_ {
        self.events.try_iter()
    }
}

impl Tab {
    pub fn backend_mut(&mut self) -> &mut TerminalBackend {
        &mut self.panes[self.active_pane].backend
    }

    pub fn title(&self) -> &str {
        self.panes
            .get(self.active_pane)
            .map(|pane| pane.title.as_str())
            .unwrap_or("shell")
    }
}

pub fn select_active_after_removal(ids: &[u64], removed: u64, current: Option<u64>) -> Option<u64> {
    if ids.is_empty() {
        return None;
    }
    if current != Some(removed) {
        return current.filter(|id| ids.contains(id));
    }
    match ids.binary_search(&removed) {
        Ok(index) => ids
            .get(index + 1)
            .or_else(|| ids.get(index.wrapping_sub(1)))
            .copied(),
        Err(index) => ids
            .get(index)
            .or_else(|| ids.get(index.wrapping_sub(1)))
            .copied(),
    }
}

pub fn select_relative(ids: &[u64], current: Option<u64>, delta: isize) -> Option<u64> {
    if ids.is_empty() {
        return None;
    }
    let index = current
        .and_then(|id| ids.binary_search(&id).ok())
        .unwrap_or(0);
    let next = (index as isize + delta).rem_euclid(ids.len() as isize) as usize;
    ids.get(next).copied()
}

// TODO(#69): v1 pane-model scaffolding; wire split-pane UI, then drop the allow.
#[allow(dead_code)]
pub fn select_pane_index(count: usize, current: usize, delta: isize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let current = current.min(count - 1);
    Some((current as isize + delta).rem_euclid(count as isize) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_tabs_left_means_no_active_tab() {
        assert_eq!(select_active_after_removal(&[], 0, Some(0)), None);
    }

    #[test]
    fn inactive_tab_keeps_current_selection() {
        assert_eq!(select_active_after_removal(&[0, 1], 0, Some(1)), Some(1));
    }

    #[test]
    fn removing_active_tab_selects_next() {
        assert_eq!(select_active_after_removal(&[1, 2], 0, Some(0)), Some(1));
    }

    #[test]
    fn removing_last_tab_selects_previous() {
        assert_eq!(select_active_after_removal(&[0, 1], 2, Some(2)), Some(1));
    }

    #[test]
    fn removing_middle_tab_selects_next() {
        assert_eq!(select_active_after_removal(&[0, 2], 1, Some(1)), Some(2));
    }

    #[test]
    fn relative_selection_moves_right() {
        assert_eq!(select_relative(&[0, 1, 2], Some(0), 1), Some(1));
    }

    #[test]
    fn relative_selection_moves_left() {
        assert_eq!(select_relative(&[0, 1, 2], Some(2), -1), Some(1));
    }

    #[test]
    fn relative_selection_wraps_right() {
        assert_eq!(select_relative(&[0, 1, 2], Some(2), 1), Some(0));
    }

    #[test]
    fn relative_selection_wraps_left() {
        assert_eq!(select_relative(&[0, 1, 2], Some(0), -1), Some(2));
    }

    #[test]
    fn relative_selection_without_tabs_returns_none() {
        assert_eq!(select_relative(&[], None, 1), None);
    }

    #[test]
    fn relative_selection_with_missing_current_starts_at_zero() {
        assert_eq!(select_relative(&[0, 1], Some(99), 1), Some(1));
    }

    #[test]
    fn pane_selection_wraps_in_both_directions() {
        assert_eq!(select_pane_index(3, 0, 1), Some(1));
        assert_eq!(select_pane_index(3, 0, -1), Some(2));
        assert_eq!(select_pane_index(3, 2, 1), Some(0));
        assert_eq!(select_pane_index(1, 0, 1), Some(0));
        assert_eq!(select_pane_index(0, 0, 1), None);
    }
}
