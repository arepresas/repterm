use std::path::PathBuf;
use std::time::Duration;

/// Long-running commands finish quietly in background tabs unless they cross
/// this threshold. `None` disables notifications and badges entirely.
pub const DEFAULT_THRESHOLD_SECS: u64 = 30;

pub const THRESHOLD_CHOICES: &[(Option<u64>, &str)] = &[
    (Some(10), "10 seconds"),
    (Some(30), "30 seconds"),
    (Some(60), "60 seconds"),
    (None, "Never"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskBadge {
    Success,
    Failure,
}

impl TaskBadge {
    pub fn from_exit_code(code: Option<i32>) -> Self {
        if code == Some(0) {
            Self::Success
        } else {
            Self::Failure
        }
    }

    pub fn is_failure(self) -> bool {
        self == Self::Failure
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskFinished {
    pub tab_id: u64,
    pub tab_number: usize,
    pub command: String,
    pub code: Option<i32>,
    pub elapsed: Duration,
    pub focused: bool,
    pub detail: Option<String>,
}

impl TaskFinished {
    pub fn succeeded(&self) -> bool {
        self.code == Some(0)
    }

    pub fn failed(&self) -> bool {
        !self.succeeded()
    }

    /// A focused tab only needs attention when the command failed; a background
    /// tab is worth reporting whether it succeeded or failed.
    pub fn should_notify(&self) -> bool {
        !self.focused || self.failed()
    }

    pub fn title(&self) -> String {
        let command = clip(self.command.trim(), 48);
        let status = if self.failed() { "failed" } else { "finished" };
        format!("repterm: {command} {status} (tab {})", self.tab_number)
    }

    pub fn body(&self, detail: Option<&str>) -> String {
        let code = self
            .code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".to_owned());
        let mut body = format!("Exit code {code} after {}", format_elapsed(self.elapsed));
        if let Some(detail) = detail.map(str::trim).filter(|text| !text.is_empty()) {
            body.push_str(": ");
            body.push_str(detail);
        }
        body
    }
}

fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds >= 60 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

pub fn threshold_label(threshold: Option<u64>) -> String {
    match threshold {
        Some(seconds) => format!("{seconds} seconds"),
        None => "Never".to_owned(),
    }
}

pub fn first_error_line(lines: &[String]) -> Option<String> {
    lines
        .iter()
        .rev()
        .find_map(|line| {
            let text = line.trim();
            if text.is_empty() {
                return None;
            }
            let lower = text.to_ascii_lowercase();
            (lower.contains("error")
                || lower.contains("failed")
                || lower.contains("panic")
                || lower.contains("fatal"))
            .then(|| clip(text, 200))
        })
        .or_else(|| {
            lines
                .iter()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| clip(line.trim(), 200))
        })
}

fn clip(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = text.chars().skip(count - keep).collect();
    format!("…{tail}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandMarker {
    PromptStart,
    PromptEnd,
    Started(Option<String>),
    Finished(Option<i32>),
    /// Working directory reported by the shell prompt hook (OSC 7).
    Cwd(PathBuf),
}

/// Incremental reader for OSC 133/633 command markers. Shell hooks append the
/// same sequences a host terminal would emit, and this keeps partial sequences
/// between polls.
#[derive(Debug, Default)]
pub struct MarkerBuffer {
    pending: Vec<u8>,
}

impl MarkerBuffer {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<CommandMarker> {
        self.pending.extend_from_slice(bytes);
        let mut markers = Vec::new();
        loop {
            let Some(start) = find_subslice(&self.pending, b"\x1b]") else {
                // An escape byte at the end may be the first half of a marker.
                let trailing_escape = self.pending.last() == Some(&0x1b);
                self.pending.clear();
                if trailing_escape {
                    self.pending.push(0x1b);
                }
                break;
            };
            if start > 0 {
                self.pending.drain(..start);
            }
            let Some((end, terminator_len)) = find_osc_end(&self.pending) else {
                break;
            };
            let content = self.pending[2..end].to_vec();
            self.pending.drain(..end + terminator_len);
            if let Some(marker) = parse_marker(&content) {
                markers.push(marker);
            }
        }
        if self.pending.len() > 8192 {
            self.pending.clear();
        }
        markers
    }
}

fn parse_marker(content: &[u8]) -> Option<CommandMarker> {
    let fields: Vec<&[u8]> = content.split(|byte| *byte == b';').collect();
    if fields[0] == b"7" {
        let uri = content.strip_prefix(b"7;")?;
        let rest = uri.strip_prefix(b"file://")?;
        let slash = rest.iter().position(|byte| *byte == b'/')?;
        let path = String::from_utf8_lossy(&rest[slash..]).into_owned();
        return (!path.is_empty()).then_some(CommandMarker::Cwd(PathBuf::from(path)));
    }
    if fields.len() < 2 || (fields[0] != b"633" && fields[0] != b"133") {
        return None;
    }
    match fields[1] {
        b"A" => Some(CommandMarker::PromptStart),
        b"B" => Some(CommandMarker::PromptEnd),
        b"C" => {
            let command = fields[2..]
                .iter()
                .map(|field| String::from_utf8_lossy(field))
                .collect::<Vec<_>>()
                .join(";");
            // Only trim the trailing newline: a leading space is meaningful
            // (HIST_IGNORE_SPACE), and history filtering needs to see it.
            let command = command.trim_end();
            Some(CommandMarker::Started(
                (!command.trim().is_empty()).then(|| command.to_owned()),
            ))
        }
        b"D" => {
            let code = fields
                .get(2)
                .map(|field| String::from_utf8_lossy(field))
                .and_then(|code| code.trim().parse::<i32>().ok());
            Some(CommandMarker::Finished(code))
        }
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn find_osc_end(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut index = 2;
    while index < bytes.len() {
        match bytes[index] {
            0x07 => return Some((index, 1)),
            0x1b if bytes.get(index + 1) == Some(&b'\\') => return Some((index, 2)),
            _ => index += 1,
        }
    }
    None
}

/// Desktop notifications are implemented only on Linux through XDG/zbus
/// (`notify-rust`). Other targets still update tab badges but never pretend a
/// desktop notification was delivered.
pub const DESKTOP_NOTIFICATIONS_SUPPORTED: bool = cfg!(target_os = "linux");

/// Settings text describing the desktop-notification contract for a platform.
pub fn settings_note(supported: bool) -> &'static str {
    if supported {
        "Desktop notifications and tab badges for commands that finish in the background."
    } else {
        "Tab badges work on this platform; desktop notifications are Linux-only and are not sent here."
    }
}

pub fn settings_note_for_current_platform() -> &'static str {
    settings_note(DESKTOP_NOTIFICATIONS_SUPPORTED)
}

#[cfg(target_os = "linux")]
pub fn show(
    task: TaskFinished,
    detail: Option<String>,
    focus_on_click: bool,
    focus_tx: std::sync::mpsc::Sender<u64>,
) {
    std::thread::spawn(move || {
        use notify_rust::Notification;

        let mut notification = Notification::new();
        notification
            .appname("repterm")
            .summary(&task.title())
            .body(&task.body(detail.as_deref()))
            .icon("utilities-terminal")
            .sound_name("message-new-instant");
        if focus_on_click {
            notification.action("default", "Focus repterm");
        }
        match notification.show() {
            Ok(handle) if focus_on_click => {
                let tab_id = task.tab_id;
                handle.wait_for_action(move |action| {
                    if action == "default" {
                        let _ = focus_tx.send(tab_id);
                    }
                });
            }
            Ok(_) => {}
            Err(err) => log::warn!("desktop notification failed: {err}"),
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub fn show(
    task: TaskFinished,
    detail: Option<String>,
    _focus_on_click: bool,
    _focus_tx: std::sync::mpsc::Sender<u64>,
) {
    // macOS and Windows degrade gracefully: the tab badge is still updated by
    // the UI, but no desktop notification is sent or reported as delivered.
    log::debug!(
        "desktop notifications are unsupported on this platform; skipping {} ({})",
        task.title(),
        task.body(detail.as_deref())
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_support_matches_the_target_platform() {
        assert_eq!(DESKTOP_NOTIFICATIONS_SUPPORTED, cfg!(target_os = "linux"));
        assert!(settings_note(true).contains("Desktop notifications"));
        assert!(settings_note(false).contains("Linux-only"));
        assert!(settings_note(false).contains("Tab badges work"));
        assert_eq!(
            settings_note_for_current_platform(),
            settings_note(DESKTOP_NOTIFICATIONS_SUPPORTED)
        );
    }

    #[test]
    fn threshold_defaults_to_thirty_seconds() {
        assert_eq!(DEFAULT_THRESHOLD_SECS, 30);
        assert!(THRESHOLD_CHOICES.contains(&(Some(30), "30 seconds")));
        assert!(THRESHOLD_CHOICES.contains(&(None, "Never")));
    }

    #[test]
    fn badges_follow_the_exit_code() {
        assert_eq!(TaskBadge::from_exit_code(Some(0)), TaskBadge::Success);
        assert_eq!(TaskBadge::from_exit_code(Some(1)), TaskBadge::Failure);
        assert_eq!(TaskBadge::from_exit_code(None), TaskBadge::Failure);
    }

    #[test]
    fn focused_success_does_not_notify_but_failure_and_background_do() {
        let mut task = TaskFinished {
            tab_id: 1,
            tab_number: 2,
            command: "cargo test".into(),
            code: Some(0),
            elapsed: Duration::from_secs(45),
            focused: true,
            detail: None,
        };
        assert!(!task.should_notify());
        task.code = Some(1);
        assert!(task.should_notify());
        task.focused = false;
        task.code = Some(0);
        assert!(task.should_notify());
    }

    #[test]
    fn title_names_the_command_tab_and_result() {
        let task = TaskFinished {
            tab_id: 4,
            tab_number: 2,
            command: "cargo test".into(),
            code: Some(1),
            elapsed: Duration::from_secs(45),
            focused: false,
            detail: None,
        };
        assert_eq!(task.title(), "repterm: cargo test failed (tab 2)");
        assert_eq!(
            task.body(Some("error[E0308]: mismatched types")),
            "Exit code 1 after 45s: error[E0308]: mismatched types"
        );
    }

    #[test]
    fn parses_osc_633_and_133_markers() {
        let mut buffer = MarkerBuffer::default();
        assert_eq!(
            buffer.push(b"\x1b]633;C;cargo test\x07\x1b]633;D;1\x07"),
            vec![
                CommandMarker::Started(Some("cargo test".to_owned())),
                CommandMarker::Finished(Some(1)),
            ]
        );
        assert_eq!(
            buffer.push(b"\x1b]133;A\x1b\\\x1b]133;B\x07\x1b]133;D;0\x1b\\"),
            vec![
                CommandMarker::PromptStart,
                CommandMarker::PromptEnd,
                CommandMarker::Finished(Some(0)),
            ]
        );
        assert_eq!(
            buffer.push(b"\x1b]7;file://localhost/tmp/work\x07"),
            vec![CommandMarker::Cwd(PathBuf::from("/tmp/work"))]
        );
    }

    #[test]
    fn keeps_split_markers_between_polls() {
        let mut buffer = MarkerBuffer::default();
        assert!(buffer.push(b"\x1b]633;D").is_empty());
        assert_eq!(
            buffer.push(b";2\x07"),
            vec![CommandMarker::Finished(Some(2))]
        );
    }

    #[test]
    fn ignores_unrelated_osc_sequences() {
        let mut buffer = MarkerBuffer::default();
        assert!(buffer.push(b"\x1b]0;title\x07").is_empty());
    }

    #[test]
    fn picks_the_latest_error_looking_line() {
        let lines = vec![
            "running tests".to_owned(),
            "error: build failed".to_owned(),
            "done".to_owned(),
        ];
        assert_eq!(
            first_error_line(&lines).as_deref(),
            Some("error: build failed")
        );
        assert_eq!(first_error_line(&[]), None);
    }
}
