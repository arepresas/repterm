//! Listening TCP/UDP socket inspection helpers for Linux.
//!
//! Read-only scans prefer `ss` from iproute2 and fall back to `lsof`. Both
//! tools can be affected by permissions: `ss` still lists sockets owned by
//! other users but omits their process details, while `lsof` may omit those
//! sockets entirely. The returned [`PortScan`] keeps those partial results and
//! attaches a warning instead of hiding them.
//!
//! Terminating a listener uses the same validated `kill -TERM <pid>` command
//! builder as the process panel. The UI must show the exact target and command
//! and ask for confirmation before running it.

use crate::procs::{self, CommandSpec, Signal};
use std::net::{IpAddr, Ipv4Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListeningPort {
    pub protocol: Protocol,
    /// Host/address as reported by the scan tool, without IPv6 brackets.
    pub address: String,
    pub port: u16,
    pub pid: Option<u32>,
    pub process: Option<String>,
    /// Best-effort process working directory, used to associate panes.
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortId {
    pub protocol: Protocol,
    pub address: String,
    pub port: u16,
    pub pid: Option<u32>,
}

impl ListeningPort {
    pub fn endpoint(&self) -> String {
        if self.address.contains(':') {
            format!("[{}]:{}", self.address, self.port)
        } else {
            format!("{}:{}", self.address, self.port)
        }
    }

    pub fn id(&self) -> PortId {
        PortId {
            protocol: self.protocol,
            address: self.address.clone(),
            port: self.port,
            pid: self.pid,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortScan {
    pub ports: Vec<ListeningPort>,
    pub tool: String,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneRef {
    pub pane_id: u64,
    pub label: String,
    pub cwd: Option<String>,
}

impl PaneRef {
    pub fn display(&self) -> String {
        let project = self
            .cwd
            .as_deref()
            .and_then(|cwd| std::path::Path::new(cwd).file_name())
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty());
        match project {
            Some(project) => format!("{} ({project})", self.label),
            None => self.label.clone(),
        }
    }
}

pub fn ss_command() -> CommandSpec {
    CommandSpec {
        program: "ss".to_owned(),
        args: vec![
            "-l".to_owned(),
            "-t".to_owned(),
            "-u".to_owned(),
            "-n".to_owned(),
            "-p".to_owned(),
        ],
    }
}

pub fn lsof_command() -> CommandSpec {
    CommandSpec {
        program: "lsof".to_owned(),
        args: vec![
            "-nP".to_owned(),
            "-iTCP".to_owned(),
            "-sTCP:LISTEN".to_owned(),
            "-iUDP".to_owned(),
        ],
    }
}

pub fn scan_listening_ports() -> Result<PortScan, String> {
    let ss = ss_command();
    let mut notes = Vec::new();
    let ss_result = ss.output();
    match ss_result {
        Ok(output) if output.success => {
            let mut ports = parse_ss(&output.text);
            add_visibility_warning(&mut notes, &ports, &output.text);
            enrich_cwds(&mut ports);
            return Ok(PortScan {
                ports,
                tool: "ss".to_owned(),
                warnings: notes,
            });
        }
        Ok(output) => {
            let detail = output.text.trim();
            if detail.is_empty() {
                notes.push(format!("`{}` failed; trying lsof instead.", ss.display()));
            } else {
                notes.push(format!(
                    "`{}` failed ({detail}); trying lsof instead.",
                    ss.display()
                ));
            }
        }
        Err(err) => notes.push(format!("ss is unavailable ({err}); trying lsof instead.")),
    }

    let lsof = lsof_command();
    match lsof.output() {
        Ok(output) => {
            let mut ports = parse_lsof(&output.text);
            if output.success || !ports.is_empty() || output.text.trim().is_empty() {
                if !output.success {
                    notes.push(format!(
                        "`{}` exited with a non-zero status; showing available results.",
                        lsof.display()
                    ));
                }
                add_visibility_warning(&mut notes, &ports, &output.text);
                enrich_cwds(&mut ports);
                Ok(PortScan {
                    ports,
                    tool: "lsof".to_owned(),
                    warnings: notes,
                })
            } else {
                notes.push(format!(
                    "`{}` failed: {}",
                    lsof.display(),
                    output.text.trim()
                ));
                Err(format!(
                    "Could not inspect listening ports: {}",
                    notes.join(" ")
                ))
            }
        }
        Err(err) => {
            notes.push(format!("lsof is unavailable ({err})."));
            Err(format!(
                "Could not inspect listening ports. Install iproute2 (`ss`) or `lsof` and try again. {}",
                notes.join(" ")
            ))
        }
    }
}

fn add_visibility_warning(notes: &mut Vec<String>, ports: &[ListeningPort], raw: &str) {
    let unknown = ports.iter().filter(|port| port.pid.is_none()).count();
    if unknown > 0 {
        notes.push(format!(
            "{unknown} listening socket(s) do not expose an owning process. Process visibility may be restricted to your user; run repterm as the socket owner or with elevated permissions for full details."
        ));
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("permission denied") && unknown == 0 {
        notes.push(
            "Some process details may be hidden because the scan reported restricted permissions."
                .to_owned(),
        );
    }
}

fn enrich_cwds(ports: &mut [ListeningPort]) {
    let mut cache = std::collections::HashMap::new();
    for port in ports {
        let Some(pid) = port.pid else {
            continue;
        };
        let cwd = cache.entry(pid).or_insert_with(|| process_cwd(pid)).clone();
        port.cwd = cwd;
    }
}

/// Reads the process working directory from `/proc` on Linux. Permission
/// errors simply leave the association unknown.
pub fn process_cwd(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|path| path.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Parses `ss -l -t -u -n -p` output. Header lines and non-TCP/UDP rows are
/// ignored, and IPv4/IPv6 endpoints may be bracketed.
pub fn parse_ss(output: &str) -> Vec<ListeningPort> {
    output
        .lines()
        .filter_map(|line| {
            let columns: Vec<&str> = line.split_whitespace().collect();
            if columns.len() < 6 {
                return None;
            }
            let protocol = match columns[0].to_ascii_lowercase().as_str() {
                "tcp" | "tcp6" => Protocol::Tcp,
                "udp" | "udp6" => Protocol::Udp,
                _ => return None,
            };
            let (address, port) = split_endpoint(columns[4])?;
            let process_field = if columns.len() > 6 {
                columns[6..].join(" ")
            } else {
                String::new()
            };
            let (pid, process) = parse_ss_process(&process_field);
            Some(ListeningPort {
                protocol,
                address,
                port,
                pid,
                process,
                cwd: None,
            })
        })
        .collect()
}

fn parse_ss_process(text: &str) -> (Option<u32>, Option<String>) {
    let Some(quote) = text.find('"') else {
        return (None, None);
    };
    let rest = &text[quote + 1..];
    let Some(end) = rest.find('"') else {
        return (None, None);
    };
    let raw_name = &rest[..end];
    let name = (!raw_name.is_empty() && raw_name != "?").then(|| raw_name.to_owned());
    let after_name = &rest[end + 1..];
    let pid = after_name.find("pid=").and_then(|index| {
        let digits: String = after_name[index + 4..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse::<u32>().ok().filter(|pid| *pid > 0)
    });
    (pid, name)
}

/// Parses `lsof -nP -iTCP -sTCP:LISTEN -iUDP` output.
pub fn parse_lsof(output: &str) -> Vec<ListeningPort> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with("COMMAND") {
                return None;
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.len() < 9 {
                return None;
            }
            let (pid_index, pid) = tokens
                .iter()
                .enumerate()
                .skip(1)
                .find_map(|(index, token)| token.parse::<u32>().ok().map(|pid| (index, pid)))?;
            let (protocol_index, protocol) =
                tokens.iter().enumerate().skip(pid_index + 1).find_map(
                    |(index, token)| match token.to_ascii_uppercase().as_str() {
                        "TCP" => Some((index, Protocol::Tcp)),
                        "UDP" => Some((index, Protocol::Udp)),
                        _ => None,
                    },
                )?;
            let endpoint = tokens.get(protocol_index + 1)?;
            // Connected sockets include `local->remote`; only bound/listening
            // endpoints belong in this read-only listener view.
            if endpoint.contains("->") {
                return None;
            }
            let (address, port) = split_endpoint(endpoint)?;
            let command = tokens[..pid_index].join(" ");
            let process = (!command.is_empty() && command != "?").then_some(command);
            Some(ListeningPort {
                protocol,
                address,
                port,
                pid: (pid > 0).then_some(pid),
                process,
                cwd: None,
            })
        })
        .collect()
}

fn split_endpoint(endpoint: &str) -> Option<(String, u16)> {
    let endpoint = endpoint.trim();
    if let Some(rest) = endpoint.strip_prefix('[') {
        let close = rest.find(']')?;
        let address = &rest[..close];
        let port = rest[close + 1..].strip_prefix(':')?.parse().ok()?;
        return valid_endpoint(address, port);
    }
    let (address, port) = endpoint.rsplit_once(':')?;
    let port = port.parse().ok()?;
    valid_endpoint(address, port)
}

fn valid_endpoint(address: &str, port: u16) -> Option<(String, u16)> {
    let address = address.trim();
    if address.is_empty() {
        return None;
    }
    let address = address
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(address);
    Some((address.to_owned(), port))
}

pub fn filter_ports(ports: &[ListeningPort], query: &str) -> Vec<ListeningPort> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return ports.to_vec();
    }
    ports
        .iter()
        .filter(|port| {
            let pid = port.pid.map(|pid| pid.to_string()).unwrap_or_default();
            let process = port.process.as_deref().unwrap_or("unknown");
            let cwd = port.cwd.as_deref().unwrap_or("");
            format!(
                "{} {} {} {} {} {}",
                port.protocol.as_str(),
                port.address,
                port.port,
                pid,
                process,
                cwd
            )
            .to_lowercase()
            .contains(&query)
        })
        .cloned()
        .collect()
}

/// Returns a browser URL for a local TCP listener, or `None` for UDP sockets,
/// port zero, invalid addresses and scoped IPv6 addresses that cannot be
/// represented safely in a URL host. Wildcard/unspecified addresses map to
/// `localhost`.
pub fn local_url(port: &ListeningPort) -> Option<String> {
    if port.protocol != Protocol::Tcp || port.port == 0 {
        return None;
    }
    let host = validated_url_host(&port.address)?;
    Some(format!("http://{host}:{}", port.port))
}

pub fn validated_url_host(address: &str) -> Option<String> {
    let address = address.trim();
    let address = address
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(address);
    if address.is_empty() {
        return None;
    }
    if address == "*" || address.eq_ignore_ascii_case("localhost") {
        return Some("localhost".to_owned());
    }
    // `ss` annotates some IPv4 sockets with an interface scope such as
    // `127.0.0.53%lo`; drop the scope for valid IPv4, but reject scoped IPv6
    // (zones are not valid URL host syntax here).
    let numeric = if let Some((base, scope)) = address.split_once('%') {
        if scope.is_empty() || base.parse::<Ipv4Addr>().is_err() {
            return None;
        }
        base
    } else {
        address
    };
    let ip: IpAddr = numeric.parse().ok()?;
    match ip {
        IpAddr::V4(ip) if ip.is_unspecified() => Some("localhost".to_owned()),
        IpAddr::V4(ip) if ip.is_broadcast() || ip.is_multicast() => None,
        IpAddr::V4(ip) => Some(ip.to_string()),
        IpAddr::V6(ip) if ip.is_unspecified() => Some("localhost".to_owned()),
        IpAddr::V6(ip) if ip.is_multicast() => None,
        IpAddr::V6(ip) => Some(format!("[{ip}]")),
    }
}

pub fn terminate_command(pid: u32) -> Option<CommandSpec> {
    procs::process_signal_command(pid, Signal::Term)
}

pub fn associated_pane<'a>(port: &ListeningPort, panes: &'a [PaneRef]) -> Option<&'a PaneRef> {
    let cwd = normalize_path(port.cwd.as_deref()?);
    if cwd.is_empty() {
        return None;
    }
    panes
        .iter()
        .filter(|pane| {
            pane.cwd
                .as_deref()
                .map(normalize_path)
                .filter(|pane_cwd| !pane_cwd.is_empty() && paths_related(cwd, pane_cwd))
                .is_some()
        })
        .max_by_key(|pane| pane.cwd.as_deref().map(str::len).unwrap_or(0))
}

fn normalize_path(path: &str) -> &str {
    let path = path.trim();
    if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    }
}

fn paths_related(left: &str, right: &str) -> bool {
    left == right || is_child(left, right) || is_child(right, left)
}

fn is_child(path: &str, parent: &str) -> bool {
    if parent == "/" {
        path.starts_with('/') && path.len() > 1
    } else {
        path.strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ss_ipv4_tcp_and_udp_rows() {
        let ports = parse_ss(
            "Netid State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n\
             tcp LISTEN 0 4096 127.0.0.1:3000 0.0.0.0:* users:((\"node\",pid=1234,fd=21))\n\
             udp UNCONN 0 0 127.0.0.53%lo:53 0.0.0.0:* users:((\"systemd-resolve\",pid=99,fd=12))\n",
        );
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0].protocol, Protocol::Tcp);
        assert_eq!(ports[0].address, "127.0.0.1");
        assert_eq!(ports[0].port, 3000);
        assert_eq!(ports[0].pid, Some(1234));
        assert_eq!(ports[0].process.as_deref(), Some("node"));
        assert_eq!(ports[1].protocol, Protocol::Udp);
        assert_eq!(ports[1].address, "127.0.0.53%lo");
        assert_eq!(ports[1].port, 53);
        assert_eq!(ports[1].pid, Some(99));
    }

    #[test]
    fn parses_ipv6_bracketed_and_wildcard_listeners() {
        let ports = parse_ss(
            "tcp LISTEN 0 128 [::]:22 [::]:* users:((\"sshd\",pid=42,fd=3))\n\
             udp UNCONN 0 0 [::1]:5353 [::]:* users:((\"mdns\",pid=43,fd=4))\n\
             tcp LISTEN 0 4096 *:8080 *:* users:((\"proxy\",pid=44,fd=5))\n",
        );
        assert_eq!(ports.len(), 3);
        assert_eq!(ports[0].address, "::");
        assert_eq!(ports[0].endpoint(), "[::]:22");
        assert_eq!(ports[1].address, "::1");
        assert_eq!(ports[1].protocol, Protocol::Udp);
        assert_eq!(ports[2].address, "*");
        assert_eq!(ports[2].port, 8080);
    }

    #[test]
    fn unknown_processes_keep_the_socket() {
        let ports = parse_ss(
            "tcp LISTEN 0 4096 0.0.0.0:22 0.0.0.0:*\n\
             udp UNCONN 0 0 [::]:53 [::]:* users:((\"?\",pid=?,fd=1))\n",
        );
        assert_eq!(ports.len(), 2);
        assert!(ports.iter().all(|port| port.pid.is_none()));
        assert!(ports.iter().all(|port| port.process.is_none()));
    }

    #[test]
    fn parses_lsof_ipv4_ipv6_and_skips_connected_rows() {
        let ports = parse_lsof(
            "COMMAND   PID   USER   FD   TYPE DEVICE SIZE/OFF NODE NAME\n\
             node     1234  me     21u  IPv4 12345  0t0      TCP  127.0.0.1:3000 (LISTEN)\n\
             python3  2222  me     3u   IPv6 23456  0t0      TCP  [::1]:8000 (LISTEN)\n\
             dnsmasq  3333  me     4u   IPv4 34567  0t0      UDP  *:53\n\
             node     1234  me     22u  IPv4 12346  0t0      UDP  127.0.0.1:4000->8.8.8.8:53\n",
        );
        assert_eq!(ports.len(), 3);
        assert_eq!(ports[0].protocol, Protocol::Tcp);
        assert_eq!(ports[0].address, "127.0.0.1");
        assert_eq!(ports[0].port, 3000);
        assert_eq!(ports[0].pid, Some(1234));
        assert_eq!(ports[0].process.as_deref(), Some("node"));
        assert_eq!(ports[1].address, "::1");
        assert_eq!(ports[1].port, 8000);
        assert_eq!(ports[2].protocol, Protocol::Udp);
        assert_eq!(ports[2].address, "*");
        assert_eq!(ports[2].port, 53);
    }

    #[test]
    fn builds_validated_local_urls() {
        let port = |protocol, address: &str, port| ListeningPort {
            protocol,
            address: address.to_owned(),
            port,
            pid: None,
            process: None,
            cwd: None,
        };
        assert_eq!(
            local_url(&port(Protocol::Tcp, "127.0.0.1", 3000)).as_deref(),
            Some("http://127.0.0.1:3000")
        );
        assert_eq!(
            local_url(&port(Protocol::Tcp, "[::1]", 8080)).as_deref(),
            Some("http://[::1]:8080")
        );
        assert_eq!(
            local_url(&port(Protocol::Tcp, "0.0.0.0", 5173)).as_deref(),
            Some("http://localhost:5173")
        );
        assert_eq!(
            local_url(&port(Protocol::Tcp, "::", 4000)).as_deref(),
            Some("http://localhost:4000")
        );
        assert_eq!(
            local_url(&port(Protocol::Tcp, "*", 4000)).as_deref(),
            Some("http://localhost:4000")
        );
        assert_eq!(
            local_url(&port(Protocol::Tcp, "127.0.0.53%lo", 53)).as_deref(),
            Some("http://127.0.0.53:53")
        );
        assert!(local_url(&port(Protocol::Udp, "127.0.0.1", 3000)).is_none());
        assert!(local_url(&port(Protocol::Tcp, "bad host", 3000)).is_none());
        assert!(local_url(&port(Protocol::Tcp, "fe80::1%eth0", 3000)).is_none());
        assert!(local_url(&port(Protocol::Tcp, "127.0.0.1", 0)).is_none());
    }

    #[test]
    fn unknown_process_message_is_clear_and_filtering_works() {
        let ports = parse_ss(
            "tcp LISTEN 0 4096 127.0.0.1:3000 0.0.0.0:* users:((\"node\",pid=77,fd=1))\n\
             tcp LISTEN 0 4096 [::]:22 [::]:*\n",
        );
        assert_eq!(filter_ports(&ports, "node").len(), 1);
        assert_eq!(filter_ports(&ports, "3000").len(), 1);
        assert_eq!(filter_ports(&ports, "udp").len(), 0);
        let mut warnings = Vec::new();
        add_visibility_warning(&mut warnings, &ports, "");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("do not expose an owning process"));
    }

    #[test]
    fn termination_commands_are_validated_and_quoted() {
        assert_eq!(
            terminate_command(1234).unwrap().display(),
            "kill -TERM 1234"
        );
        assert!(terminate_command(0).is_none());
        assert!(terminate_command(1).is_none());
        assert_eq!(
            procs::shell_quote("name with 'quote'"),
            "'name with '\\''quote'\\'''"
        );
        assert_eq!(
            CommandSpec {
                program: "ss".to_owned(),
                args: vec!["-l".to_owned(), "a b".to_owned()],
            }
            .display(),
            "ss -l 'a b'"
        );
    }

    #[test]
    fn associates_listeners_with_the_deepest_matching_pane() {
        let mut port =
            parse_ss("tcp LISTEN 0 4096 127.0.0.1:3000 0.0.0.0:* users:((\"node\",pid=7,fd=1))\n")
                .remove(0);
        port.cwd = Some("/work/project/server".to_owned());
        let panes = vec![
            PaneRef {
                pane_id: 1,
                label: "Tab 1 · shell".to_owned(),
                cwd: Some("/work".to_owned()),
            },
            PaneRef {
                pane_id: 2,
                label: "Tab 2 · shell".to_owned(),
                cwd: Some("/work/project".to_owned()),
            },
        ];
        assert_eq!(
            associated_pane(&port, &panes).map(|pane| pane.pane_id),
            Some(2)
        );
        port.cwd = Some("/elsewhere".to_owned());
        assert!(associated_pane(&port, &panes).is_none());
        port.cwd = None;
        assert!(associated_pane(&port, &panes).is_none());
    }
}
