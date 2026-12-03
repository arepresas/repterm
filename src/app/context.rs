use super::App;
use crate::gitinfo::{format_git_label, RepoStatus};

const MAX_TERMINAL_CONTEXT_CHARS: usize = 8000;
const MAX_CONTEXT_LINES: usize = 120;

impl App {
    fn terminal_lines(&mut self) -> Vec<String> {
        let Some(tab) = self.tabs.active_tab_mut() else {
            return Vec::new();
        };
        let mut lines: std::collections::BTreeMap<i32, String> = std::collections::BTreeMap::new();
        for indexed in tab.backend_mut().last_content().grid.display_iter() {
            lines
                .entry(indexed.point.line.0)
                .or_default()
                .push(indexed.c);
        }
        let mut lines: Vec<String> = lines
            .into_values()
            .map(|line| line.trim_end().to_owned())
            .collect();
        while lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        let start = lines.len().saturating_sub(MAX_CONTEXT_LINES);
        lines.split_off(start)
    }

    pub(super) fn chat_context(&mut self) -> String {
        let cwd = self.active_cwd();
        let selection = self
            .tabs
            .active_tab_mut()
            .map(|tab| tab.backend_mut().selectable_content())
            .unwrap_or_default();
        let selection = selection.trim();
        let lines = self.terminal_lines();
        build_context(
            self.repo.as_ref(),
            cwd.as_deref(),
            Some(selection).filter(|text| !text.is_empty()),
            &lines,
            self.settings.include_terminal_context,
        )
    }
}

fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_owned()
    } else {
        text.chars().skip(count - max).collect()
    }
}

fn build_context(
    repo: Option<&RepoStatus>,
    cwd: Option<&str>,
    selection: Option<&str>,
    lines: &[String],
    include_terminal: bool,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("Directory: {}\n", cwd.unwrap_or("(unknown)")));
    if let Some(repo) = repo {
        if let Some(git) = &repo.git {
            out.push_str(&format!("Branch: {}\n", format_git_label(git)));
        }
        if repo.changes.is_empty() {
            out.push_str("No pending changes\n");
        } else {
            out.push_str("Pending changes:\n");
            for file in &repo.changes {
                let staged = if file.staged { "staged" } else { "unstaged" };
                out.push_str(&format!(
                    "- {} [{staged}] +{} −{}\n",
                    file.path, file.added, file.removed
                ));
            }
        }
    }
    if include_terminal {
        if let Some(selection) = selection.map(str::trim).filter(|text| !text.is_empty()) {
            out.push_str("Terminal selection:\n");
            out.push_str(&tail_chars(selection, MAX_TERMINAL_CONTEXT_CHARS));
            out.push('\n');
        }
        if !lines.is_empty() {
            let joined = lines.join("\n");
            out.push_str("Latest terminal lines:\n```\n");
            out.push_str(&tail_chars(&joined, MAX_TERMINAL_CONTEXT_CHARS));
            out.push_str("\n```\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::build_context;

    #[test]
    fn context_respects_privacy_switch() {
        let lines = vec!["SECRETO_LINEA".to_owned()];
        let full = build_context(None, Some("/repo"), Some("SECRETO_SELECCION"), &lines, true);
        let redacted = build_context(
            None,
            Some("/repo"),
            Some("SECRETO_SELECCION"),
            &lines,
            false,
        );
        assert!(full.contains("SECRETO_LINEA") && full.contains("SECRETO_SELECCION"));
        assert!(redacted.contains("/repo"));
        assert!(!redacted.contains("SECRETO_LINEA") && !redacted.contains("SECRETO_SELECCION"));
    }
}
