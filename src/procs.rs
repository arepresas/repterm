//! Linux process and service inspection helpers.
//!
//! The panel intentionally wraps the standard `ps`, `systemctl`, `journalctl`
//! and `kill` programs instead of reading `/proc` directly. That keeps the
//! parsing small and matches what an administrator would run by hand.
//!
//! Mutating commands are only ever built here; the UI must show the returned
//! command and ask for confirmation before running it. Read-only commands
//! (process listing, unit status, journal views) can run without approval.

use std::path::Path;
use std::process::Command;

#[derive(Clone, Debug, PartialEq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub user: String,
    pub cpu: f32,
    pub mem: f32,
    pub state: String,
    pub name: String,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcessRow {
    pub process: ProcessInfo,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceUnit {
    pub name: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Term,
    Kill,
}

impl Signal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Term => "TERM",
            Self::Kill => "KILL",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Term => "Terminate (SIGTERM)",
            Self::Kill => "Force kill (SIGKILL)",
        }
    }
}

pub const JOURNAL_PRIORITIES: &[&str] = &[
    "emerg", "alert", "crit", "err", "warning", "notice", "info", "debug",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl CommandSpec {
    /// A shell-quoted rendering used by the confirmation card and messages.
    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .map(shell_quote)
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn output(&self) -> Result<CommandOutput, String> {
        let output = Command::new(&self.program)
            .args(&self.args)
            .output()
            .map_err(|err| format!("could not run {}: {err}", self.program))?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&stderr);
        }
        Ok(CommandOutput {
            success: output.status.success(),
            text,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub text: String,
}

pub fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    let safe = value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "-_./:@,+=".contains(ch));
    if safe {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

pub fn process_list_command() -> CommandSpec {
    CommandSpec {
        program: "ps".to_owned(),
        args: vec![
            "-eo".to_owned(),
            "pid=,ppid=,user=,pcpu=,pmem=,stat=,comm=,args=".to_owned(),
        ],
    }
}

pub fn list_processes() -> Result<Vec<ProcessInfo>, String> {
    let spec = process_list_command();
    let output = spec.output()?;
    if !output.success {
        return Err(if output.text.trim().is_empty() {
            format!("{} failed", spec.display())
        } else {
            output.text
        });
    }
    Ok(parse_ps(&output.text))
}

/// Parses `ps -eo pid=,ppid=,user=,pcpu=,pmem=,stat=,comm=,args=`.
pub fn parse_ps(output: &str) -> Vec<ProcessInfo> {
    output.lines().filter_map(parse_ps_line).collect()
}

fn parse_ps_line(line: &str) -> Option<ProcessInfo> {
    let mut fields = line.split_whitespace();
    let pid = fields.next()?.parse().ok()?;
    let ppid = fields.next()?.parse().ok()?;
    let user = fields.next()?.to_owned();
    let cpu = fields.next()?.parse().unwrap_or(0.0);
    let mem = fields.next()?.parse().unwrap_or(0.0);
    let state = fields.next()?.to_owned();
    let name = fields.next()?.to_owned();
    let command = fields.collect::<Vec<_>>().join(" ");
    Some(ProcessInfo {
        pid,
        ppid,
        user,
        cpu,
        mem,
        state,
        name,
        command: if command.is_empty() {
            String::new()
        } else {
            command
        },
    })
}

/// Orders processes as a parent/child tree. Orphans are roots and a cycle is
/// broken by the visited set so a malformed `ps` row can never hang the UI.
pub fn process_tree(processes: &[ProcessInfo]) -> Vec<ProcessRow> {
    use std::collections::{HashMap, HashSet};

    let pids: HashSet<u32> = processes.iter().map(|process| process.pid).collect();
    let mut by_parent: HashMap<u32, Vec<usize>> = HashMap::new();
    for (index, process) in processes.iter().enumerate() {
        let parent =
            (process.ppid != process.pid && pids.contains(&process.ppid)).then_some(process.ppid);
        by_parent
            .entry(parent.unwrap_or(0))
            .or_default()
            .push(index);
    }
    for children in by_parent.values_mut() {
        children.sort_by(|&left, &right| {
            processes[right]
                .cpu
                .partial_cmp(&processes[left].cpu)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| processes[left].pid.cmp(&processes[right].pid))
        });
    }

    fn walk(
        index: usize,
        depth: usize,
        processes: &[ProcessInfo],
        by_parent: &std::collections::HashMap<u32, Vec<usize>>,
        visited: &mut std::collections::HashSet<u32>,
        rows: &mut Vec<ProcessRow>,
    ) {
        let process = &processes[index];
        if !visited.insert(process.pid) {
            return;
        }
        rows.push(ProcessRow {
            process: process.clone(),
            depth,
        });
        if let Some(children) = by_parent.get(&process.pid) {
            for &child in children {
                walk(child, depth + 1, processes, by_parent, visited, rows);
            }
        }
    }

    let mut rows = Vec::with_capacity(processes.len());
    let mut visited = HashSet::with_capacity(processes.len());
    if let Some(roots) = by_parent.get(&0) {
        for &root in roots {
            walk(root, 0, processes, &by_parent, &mut visited, &mut rows);
        }
    }
    // A process whose parent points at a cycle, or a root that was not keyed
    // under 0, still needs a row. Sort the remainder for a stable display.
    let mut rest: Vec<usize> = (0..processes.len())
        .filter(|&index| !visited.contains(&processes[index].pid))
        .collect();
    rest.sort_by(|&left, &right| {
        processes[right]
            .cpu
            .partial_cmp(&processes[left].cpu)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| processes[left].pid.cmp(&processes[right].pid))
    });
    for index in rest {
        walk(index, 0, processes, &by_parent, &mut visited, &mut rows);
    }
    rows
}

pub fn filter_processes(processes: &[ProcessInfo], query: &str) -> Vec<ProcessInfo> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return processes.to_vec();
    }
    processes
        .iter()
        .filter(|process| {
            let text = format!(
                "{} {} {} {} {}",
                process.pid, process.ppid, process.user, process.name, process.command
            )
            .to_lowercase();
            text.contains(&query)
        })
        .cloned()
        .collect()
}

pub fn service_list_command() -> CommandSpec {
    CommandSpec {
        program: "systemctl".to_owned(),
        args: vec![
            "list-units".to_owned(),
            "--type=service".to_owned(),
            "--all".to_owned(),
            "--no-pager".to_owned(),
            "--no-legend".to_owned(),
            "--plain".to_owned(),
        ],
    }
}

pub fn list_service_units() -> Result<Vec<ServiceUnit>, String> {
    let spec = service_list_command();
    let output = spec.output()?;
    if !output.success {
        return Err(if output.text.trim().is_empty() {
            format!("{} failed", spec.display())
        } else {
            output.text
        });
    }
    Ok(parse_units(&output.text))
}

/// Parses `systemctl list-units --no-legend --plain` output.
pub fn parse_units(output: &str) -> Vec<ServiceUnit> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_start_matches(['●', '*']).trim();
            let mut fields = line.split_whitespace();
            let name = fields.next()?.to_owned();
            if name == "UNIT" || name == "0" {
                return None;
            }
            let load = fields.next()?.to_owned();
            let active = fields.next()?.to_owned();
            let sub = fields.next()?.to_owned();
            let description = fields.collect::<Vec<_>>().join(" ");
            Some(ServiceUnit {
                name,
                load,
                active,
                sub,
                description,
            })
        })
        .collect()
}

pub fn filter_units(units: &[ServiceUnit], query: &str) -> Vec<ServiceUnit> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return units.to_vec();
    }
    units
        .iter()
        .filter(|unit| {
            format!(
                "{} {} {} {}",
                unit.name, unit.load, unit.active, unit.description
            )
            .to_lowercase()
            .contains(&query)
        })
        .cloned()
        .collect()
}

pub fn service_status_command(unit: &str) -> Option<CommandSpec> {
    valid_unit(unit).then(|| CommandSpec {
        program: "systemctl".to_owned(),
        args: vec![
            "status".to_owned(),
            "--no-pager".to_owned(),
            "--".to_owned(),
            unit.trim().to_owned(),
        ],
    })
}

pub fn service_restart_command(unit: &str) -> Option<CommandSpec> {
    valid_unit(unit).then(|| CommandSpec {
        program: "systemctl".to_owned(),
        args: vec![
            "restart".to_owned(),
            "--".to_owned(),
            unit.trim().to_owned(),
        ],
    })
}

pub fn journal_command(
    unit: Option<&str>,
    priority: &str,
    since: &str,
    lines: usize,
) -> Option<CommandSpec> {
    if !valid_priority(priority) {
        return None;
    }
    let since = since.trim();
    if !since.is_empty() && !valid_since(since) {
        return None;
    }
    let mut args = vec![
        "--no-pager".to_owned(),
        "-n".to_owned(),
        lines.clamp(1, 5000).to_string(),
        "-p".to_owned(),
        priority.to_owned(),
    ];
    if let Some(unit) = unit.map(str::trim).filter(|unit| !unit.is_empty()) {
        if !valid_unit(unit) {
            return None;
        }
        args.push("-u".to_owned());
        args.push(unit.to_owned());
    }
    if !since.is_empty() {
        args.push("--since".to_owned());
        args.push(since.to_owned());
    }
    Some(CommandSpec {
        program: "journalctl".to_owned(),
        args,
    })
}

pub fn process_signal_command(pid: u32, signal: Signal) -> Option<CommandSpec> {
    // PID 1 is init and PID 0 addresses the process group; neither is a safe
    // target for a panel action.
    (pid > 1).then(|| CommandSpec {
        program: "kill".to_owned(),
        args: vec![format!("-{}", signal.as_str()), pid.to_string()],
    })
}

/// systemd exposes its runtime directory only when it is actually booted as the
/// init system. Containers often ship `systemctl` without this directory, so
/// use it as the availability check and degrade to the process view.
pub fn systemd_available() -> bool {
    systemd_available_in(Path::new("/run/systemd/system"))
}

pub fn systemd_available_in(runtime_dir: &Path) -> bool {
    runtime_dir.is_dir()
}

pub fn valid_unit(unit: &str) -> bool {
    let unit = unit.trim();
    !unit.is_empty()
        && unit.len() <= 256
        && unit
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && unit
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "@._:-+".contains(ch))
}

pub fn valid_priority(priority: &str) -> bool {
    JOURNAL_PRIORITIES.contains(&priority)
}

pub fn valid_since(since: &str) -> bool {
    let since = since.trim();
    !since.is_empty()
        && since.len() <= 128
        && !since.starts_with('-')
        && since
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || " :._/+~,-".contains(ch))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, ppid: u32, cpu: f32, name: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            user: "root".to_owned(),
            cpu,
            mem: 0.5,
            state: "S".to_owned(),
            name: name.to_owned(),
            command: format!("{name} --flag"),
        }
    }

    #[test]
    fn parses_ps_rows_and_keeps_arguments_with_spaces() {
        let parsed = parse_ps(
            "  1     0 root  0.0  0.1 Ss   systemd /sbin/init splash\n\
             42     1 me    2.5  1.2 Sl   worker  /usr/bin/worker --name 'two words'\n\
             bad row\n",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pid, 1);
        assert_eq!(parsed[0].ppid, 0);
        assert_eq!(parsed[0].name, "systemd");
        assert_eq!(parsed[1].cpu, 2.5);
        assert_eq!(parsed[1].command, "/usr/bin/worker --name 'two words'");
    }

    #[test]
    fn builds_a_parent_child_tree_and_breaks_cycles() {
        let processes = vec![
            process(1, 0, 0.0, "init"),
            process(20, 1, 1.0, "child-b"),
            process(10, 1, 5.0, "child-a"),
            process(30, 20, 0.0, "grandchild"),
            process(99, 99, 0.0, "cycle"),
        ];
        let rows = process_tree(&processes);
        let order: Vec<(u32, usize)> = rows
            .iter()
            .map(|row| (row.process.pid, row.depth))
            .collect();
        assert!(order.contains(&(1, 0)));
        assert!(order.contains(&(10, 1)));
        assert!(order.contains(&(20, 1)));
        assert!(order.contains(&(30, 2)));
        assert!(order.contains(&(99, 0)));
        assert_eq!(rows.len(), processes.len());
        // Higher CPU siblings come first.
        let child_positions: Vec<u32> = rows
            .iter()
            .filter(|row| row.depth == 1)
            .map(|row| row.process.pid)
            .collect();
        assert_eq!(child_positions, vec![10, 20]);
    }

    #[test]
    fn filters_processes_by_pid_user_name_and_command() {
        let processes = vec![process(42, 1, 0.0, "sshd")];
        assert_eq!(filter_processes(&processes, "42").len(), 1);
        assert_eq!(filter_processes(&processes, "ROOT").len(), 1);
        assert_eq!(filter_processes(&processes, "--flag").len(), 1);
        assert!(filter_processes(&processes, "nginx").is_empty());
        assert_eq!(filter_processes(&processes, "  ").len(), 1);
    }

    #[test]
    fn empty_process_and_unit_lists_have_empty_trees() {
        assert!(parse_ps("").is_empty());
        assert!(process_tree(&[]).is_empty());
        assert!(parse_units("").is_empty());
        assert!(filter_units(&[], "anything").is_empty());
    }

    #[test]
    fn parses_service_units_with_markers_and_descriptions() {
        let units = parse_units(
            "● cron.service loaded active running Regular background program processing daemon\n\
             ssh.service loaded failed failed OpenBSD Secure Shell server\n\
             UNIT LOAD ACTIVE SUB DESCRIPTION\n",
        );
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].name, "cron.service");
        assert_eq!(units[0].sub, "running");
        assert_eq!(
            units[0].description,
            "Regular background program processing daemon"
        );
        assert_eq!(units[1].active, "failed");
        assert_eq!(filter_units(&units, "ssh").len(), 1);
    }

    #[test]
    fn protected_processes_cannot_be_signalled() {
        assert!(process_signal_command(0, Signal::Term).is_none());
        assert!(process_signal_command(1, Signal::Term).is_none());
        assert_eq!(
            process_signal_command(42, Signal::Term).unwrap().display(),
            "kill -TERM 42"
        );
        assert_eq!(
            process_signal_command(42, Signal::Kill).unwrap().display(),
            "kill -KILL 42"
        );
    }

    #[test]
    fn service_commands_validate_units() {
        assert_eq!(
            service_restart_command("nginx.service").unwrap().display(),
            "systemctl restart -- nginx.service"
        );
        assert_eq!(
            service_status_command("nginx.service").unwrap().display(),
            "systemctl status --no-pager -- nginx.service"
        );
        assert!(service_restart_command("").is_none());
        assert!(service_restart_command("-bad.service").is_none());
        assert!(service_restart_command("bad unit").is_none());
        assert!(service_restart_command("../../etc/passwd").is_none());
    }

    #[test]
    fn journal_command_applies_unit_priority_time_and_line_filters() {
        let command = journal_command(Some("sshd.service"), "warning", "1 hour ago", 500)
            .unwrap()
            .display();
        assert_eq!(
            command,
            "journalctl --no-pager -n 500 -p warning -u sshd.service --since '1 hour ago'"
        );
        assert!(journal_command(None, "info", "", 200).is_some());
        assert!(journal_command(Some("sshd.service"), "verbose", "", 200).is_none());
        assert!(journal_command(None, "info", "-1 hour", 200).is_none());
        assert!(journal_command(Some("bad unit"), "info", "", 200).is_none());
    }

    #[test]
    fn command_display_quotes_arguments_safely() {
        let spec = CommandSpec {
            program: "echo".to_owned(),
            args: vec!["it's".to_owned(), "ok".to_owned()],
        };
        assert_eq!(spec.display(), "echo 'it'\\''s' ok");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn systemd_availability_uses_the_runtime_directory() {
        let dir = std::env::temp_dir().join(format!("repterm-systemd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(systemd_available_in(&dir));
        std::fs::remove_dir_all(&dir).ok();
        assert!(!systemd_available_in(&dir));
    }
}
