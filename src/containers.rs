//! Linux container and Kubernetes workflow helpers.
//!
//! The panel wraps Docker/Podman and `kubectl` rather than talking to their
//! daemons or APIs directly. Read-only inspection is separated from mutating
//! commands: every command that starts, stops, restarts, removes, or executes
//! in a workload is built here so the UI can show the exact target and ask for
//! confirmation before running it.

use crate::procs::{CommandOutput, CommandSpec};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Mutating actions (start/stop/restart/remove) get a longer deadline than
/// read-only inspection, but a wedged daemon must not pend forever.
const ACTION_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerCli {
    Docker,
    Podman,
}

impl ContainerCli {
    pub const ALL: [Self; 2] = [Self::Docker, Self::Podman];

    pub fn program(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Docker => "Docker",
            Self::Podman => "Podman",
        }
    }

    pub fn list_command(self) -> CommandSpec {
        CommandSpec {
            program: self.program().to_owned(),
            args: vec![
                "ps".to_owned(),
                "--all".to_owned(),
                "--no-trunc".to_owned(),
                "--format".to_owned(),
                "{{.ID}}\t{{.Names}}\t{{.Image}}\t{{.State}}\t{{.Status}}\t{{.Ports}}".to_owned(),
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerInfo {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: String,
}

impl ContainerInfo {
    /// The stable CLI target used by actions. Prefer the name when it passes
    /// target validation, otherwise fall back to the container id.
    pub fn target(&self) -> &str {
        if valid_container_target(&self.name) {
            &self.name
        } else {
            &self.id
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
    Remove,
}

impl ContainerAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
            Self::Remove => "Remove",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Remove => "rm",
        }
    }

    pub fn effect(self) -> &'static str {
        match self {
            Self::Start => "Starts the selected container.",
            Self::Stop => "Stops the selected container.",
            Self::Restart => "Restarts the selected container; running processes are restarted.",
            Self::Remove => "Removes the selected container. Unsaved container state is lost.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KubeTarget {
    pub context: String,
    pub namespace: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PodInfo {
    pub name: String,
    pub namespace: String,
    pub phase: String,
    pub ready: String,
    pub restarts: u64,
    pub node: String,
}

pub fn find_in_path(program: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let path = path?;
    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

pub fn available_container_clis() -> Vec<ContainerCli> {
    let path = std::env::var_os("PATH");
    available_container_clis_in(path.as_deref())
}

pub fn available_container_clis_in(path: Option<&OsStr>) -> Vec<ContainerCli> {
    ContainerCli::ALL
        .into_iter()
        .filter(|cli| find_in_path(cli.program(), path).is_some())
        .collect()
}

pub fn missing_container_tools_message(available: &[ContainerCli]) -> Option<String> {
    available.is_empty().then(|| {
        "Docker and Podman were not found in PATH. Install Docker or Podman, make sure its CLI is on PATH, then choose Refresh.".to_owned()
    })
}

pub fn kubectl_available() -> bool {
    let path = std::env::var_os("PATH");
    find_in_path("kubectl", path.as_deref()).is_some()
}

pub fn list_containers(cli: ContainerCli) -> Result<Vec<ContainerInfo>, String> {
    let spec = cli.list_command();
    let output = output_with_timeout(&spec, READ_TIMEOUT)?;
    if !output.success {
        return Err(command_error(&spec, &output));
    }
    Ok(parse_containers(&output.text))
}

/// Parses the tab-separated output of `docker ps`/`podman ps --format`.
pub fn parse_containers(output: &str) -> Vec<ContainerInfo> {
    output
        .lines()
        .filter_map(|line| {
            if line.trim().is_empty() {
                return None;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() < 6 {
                return None;
            }
            let id = fields[0].trim();
            let name = fields[1].trim();
            if id.is_empty() || name.is_empty() {
                return None;
            }
            Some(ContainerInfo {
                id: id.to_owned(),
                name: name.to_owned(),
                image: fields[2].trim().to_owned(),
                state: fields[3].trim().to_owned(),
                status: fields[4].trim().to_owned(),
                ports: fields[5].trim().to_owned(),
            })
        })
        .collect()
}

pub fn filter_containers(containers: &[ContainerInfo], query: &str) -> Vec<ContainerInfo> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return containers.to_vec();
    }
    containers
        .iter()
        .filter(|container| {
            format!(
                "{} {} {} {} {} {}",
                container.id,
                container.name,
                container.image,
                container.state,
                container.status,
                container.ports
            )
            .to_lowercase()
            .contains(&query)
        })
        .cloned()
        .collect()
}

pub fn valid_container_target(target: &str) -> bool {
    let target = target.trim();
    !target.is_empty()
        && target.len() <= 128
        && !target.contains("..")
        && target
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && target
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_.-".contains(ch))
}

pub fn container_action_command(
    cli: ContainerCli,
    action: ContainerAction,
    target: &str,
) -> Option<CommandSpec> {
    if !valid_container_target(target) {
        return None;
    }
    Some(CommandSpec {
        program: cli.program().to_owned(),
        args: vec![action.verb().to_owned(), target.trim().to_owned()],
    })
}

pub fn container_exec_command(cli: ContainerCli, target: &str) -> Option<CommandSpec> {
    if !valid_container_target(target) {
        return None;
    }
    Some(CommandSpec {
        program: cli.program().to_owned(),
        args: vec![
            "exec".to_owned(),
            "-it".to_owned(),
            target.trim().to_owned(),
            "/bin/sh".to_owned(),
        ],
    })
}

pub fn container_logs_command(cli: ContainerCli, target: &str) -> Option<CommandSpec> {
    if !valid_container_target(target) {
        return None;
    }
    Some(CommandSpec {
        program: cli.program().to_owned(),
        args: vec![
            "logs".to_owned(),
            "--follow".to_owned(),
            "--tail".to_owned(),
            "200".to_owned(),
            target.trim().to_owned(),
        ],
    })
}

pub fn kube_config_command() -> CommandSpec {
    CommandSpec {
        program: "kubectl".to_owned(),
        args: vec![
            "config".to_owned(),
            "view".to_owned(),
            "--minify".to_owned(),
            "--output".to_owned(),
            "json".to_owned(),
        ],
    }
}

pub fn load_kube_target() -> Result<KubeTarget, String> {
    if !kubectl_available() {
        return Err("kubectl was not found in PATH. Install kubectl and configure a kubeconfig to use the Kubernetes workflow.".to_owned());
    }
    let spec = kube_config_command();
    let output = output_with_timeout(&spec, READ_TIMEOUT)?;
    if !output.success {
        return Err(command_error(&spec, &output));
    }
    parse_kube_config(&output.text)
}

/// Reads the active context and its namespace from `kubectl config view
/// --minify --output json` so both values come from one snapshot.
pub fn parse_kube_config(output: &str) -> Result<KubeTarget, String> {
    let root: serde_json::Value = serde_json::from_str(output)
        .map_err(|err| format!("kubectl returned invalid config JSON: {err}"))?;
    let context = root
        .get("current-context")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .unwrap_or("");
    if context.is_empty() {
        return Err(
            "kubectl reports no active context. Select one with `kubectl config use-context`."
                .to_owned(),
        );
    }
    if !valid_kube_context(context) {
        return Err(format!(
            "Active Kubernetes context '{context}' contains unsupported characters"
        ));
    }
    let namespace = root
        .get("contexts")
        .and_then(|value| value.as_array())
        .and_then(|contexts| {
            contexts.iter().find_map(|entry| {
                (entry.get("name").and_then(|value| value.as_str()) == Some(context)).then(|| {
                    entry
                        .pointer("/context/namespace")
                        .and_then(|value| value.as_str())
                        .map(str::trim)
                        .unwrap_or("")
                })
            })
        })
        .filter(|namespace| !namespace.is_empty())
        .unwrap_or("default");
    if !valid_kube_namespace(namespace) {
        return Err(format!(
            "Kubernetes namespace '{namespace}' is not a valid namespace name"
        ));
    }
    Ok(KubeTarget {
        context: context.to_owned(),
        namespace: namespace.to_owned(),
    })
}

pub fn list_pods_command(target: &KubeTarget) -> Option<CommandSpec> {
    if !valid_kube_target(target) {
        return None;
    }
    Some(CommandSpec {
        program: "kubectl".to_owned(),
        args: vec![
            "get".to_owned(),
            "pods".to_owned(),
            "--request-timeout=10s".to_owned(),
            "--context".to_owned(),
            target.context.trim().to_owned(),
            "--namespace".to_owned(),
            target.namespace.trim().to_owned(),
            "--output".to_owned(),
            "json".to_owned(),
        ],
    })
}

pub fn list_pods(target: &KubeTarget) -> Result<Vec<PodInfo>, String> {
    let spec = list_pods_command(target)
        .ok_or_else(|| "Kubernetes context, namespace, or target is not valid".to_owned())?;
    let output = output_with_timeout(&spec, READ_TIMEOUT)?;
    if !output.success {
        return Err(command_error(&spec, &output));
    }
    parse_pods(&output.text)
}

pub fn parse_pods(output: &str) -> Result<Vec<PodInfo>, String> {
    let root: serde_json::Value = serde_json::from_str(output)
        .map_err(|err| format!("kubectl returned invalid pod JSON: {err}"))?;
    let items = root
        .get("items")
        .and_then(|value| value.as_array())
        .ok_or_else(|| "kubectl output has no pod list".to_owned())?;
    let mut pods = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item.pointer("/metadata/name").and_then(|v| v.as_str()) else {
            continue;
        };
        let namespace = item
            .pointer("/metadata/namespace")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let phase = item
            .pointer("/status/phase")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown")
            .to_owned();
        let declared = item
            .pointer("/spec/containers")
            .and_then(|v| v.as_array())
            .map(|containers| containers.len())
            .unwrap_or(0);
        let statuses = item
            .pointer("/status/containerStatuses")
            .and_then(|v| v.as_array());
        let ready = statuses
            .map(|statuses| {
                statuses
                    .iter()
                    .filter(|status| status.get("ready").and_then(|v| v.as_bool()) == Some(true))
                    .count()
            })
            .unwrap_or(0);
        let total = declared.max(statuses.map(|statuses| statuses.len()).unwrap_or(0));
        let restarts = statuses
            .map(|statuses| {
                statuses
                    .iter()
                    .map(|status| {
                        status
                            .get("restartCount")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0)
                    })
                    .sum()
            })
            .unwrap_or(0);
        let node = item
            .pointer("/spec/nodeName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        pods.push(PodInfo {
            name: name.to_owned(),
            namespace,
            phase,
            ready: format!("{ready}/{total}"),
            restarts,
            node,
        });
    }
    Ok(pods)
}

pub fn filter_pods(pods: &[PodInfo], query: &str) -> Vec<PodInfo> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return pods.to_vec();
    }
    pods.iter()
        .filter(|pod| {
            format!(
                "{} {} {} {} {}",
                pod.name, pod.namespace, pod.phase, pod.ready, pod.node
            )
            .to_lowercase()
            .contains(&query)
        })
        .cloned()
        .collect()
}

pub fn valid_kube_context(context: &str) -> bool {
    let context = context.trim();
    !context.is_empty()
        && context.len() <= 253
        && context
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && context
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_.:/@+=~#".contains(ch))
}

pub fn valid_kube_namespace(namespace: &str) -> bool {
    let namespace = namespace.trim();
    !namespace.is_empty()
        && namespace.len() <= 63
        && namespace
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        && namespace
            .chars()
            .last()
            .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        && namespace
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

pub fn valid_kube_pod(pod: &str) -> bool {
    let pod = pod.trim();
    !pod.is_empty()
        && pod.len() <= 253
        && pod
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        && pod
            .chars()
            .last()
            .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        && pod
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ".-".contains(ch))
        && !pod.contains("..")
}

pub fn valid_kube_target(target: &KubeTarget) -> bool {
    valid_kube_context(&target.context) && valid_kube_namespace(&target.namespace)
}

pub fn kube_logs_command(target: &KubeTarget, pod: &str) -> Option<CommandSpec> {
    let pod = pod.trim();
    if !valid_kube_target(target) || !valid_kube_pod(pod) {
        return None;
    }
    Some(CommandSpec {
        program: "kubectl".to_owned(),
        args: vec![
            "logs".to_owned(),
            "--follow".to_owned(),
            "--tail=200".to_owned(),
            "--context".to_owned(),
            target.context.trim().to_owned(),
            "--namespace".to_owned(),
            target.namespace.trim().to_owned(),
            pod.to_owned(),
        ],
    })
}

pub fn kube_exec_command(target: &KubeTarget, pod: &str) -> Option<CommandSpec> {
    let pod = pod.trim();
    if !valid_kube_target(target) || !valid_kube_pod(pod) {
        return None;
    }
    Some(CommandSpec {
        program: "kubectl".to_owned(),
        args: vec![
            "exec".to_owned(),
            "-it".to_owned(),
            "--context".to_owned(),
            target.context.trim().to_owned(),
            "--namespace".to_owned(),
            target.namespace.trim().to_owned(),
            pod.to_owned(),
            "--".to_owned(),
            "/bin/sh".to_owned(),
        ],
    })
}

fn command_error(spec: &CommandSpec, output: &CommandOutput) -> String {
    let text = output.text.trim();
    if text.is_empty() {
        format!("{} failed", spec.display())
    } else {
        text.to_owned()
    }
}

/// Runs a read-only inspection command with a hard deadline so a hung daemon
/// or unreachable cluster cannot leave the panel permanently loading.
fn output_with_timeout(spec: &CommandSpec, timeout: Duration) -> Result<CommandOutput, String> {
    let mut child = Command::new(&spec.program)
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("could not run {}: {err}", spec.program))?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_handle = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for {}: {err}", spec.program));
            }
        }
    };
    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    let Some(status) = status else {
        return Err(format!(
            "{} timed out after {}s",
            spec.display(),
            timeout.as_secs()
        ));
    };
    let mut text = String::from_utf8_lossy(&stdout).into_owned();
    let stderr = String::from_utf8_lossy(&stderr);
    if !status.success() && !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    Ok(CommandOutput {
        success: status.success(),
        text,
    })
}

/// Runs a confirmed mutating container action with a hard deadline so a hung
/// daemon cannot leave the action pending indefinitely.
pub fn execute_action(spec: &CommandSpec) -> Result<CommandOutput, String> {
    output_with_timeout(spec, ACTION_TIMEOUT)
}

#[cfg(test)]
mod tests;
