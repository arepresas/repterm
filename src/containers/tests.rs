use super::*;
use crate::procs::shell_quote;

#[test]
fn parses_container_rows_with_states_ports_and_skips_malformed_lines() {
    let output = "\
abc123def456\tweb\tnginx:1.27\trunning\tUp 2 hours\t0.0.0.0:8080->80/tcp, [::]:8080->80/tcp\n\
fed789\tapi\tghcr.io/acme/api:dev\texited\tExited (1) 5 minutes ago\t\n\
short line\n\
\tmissing-id\tbusybox\trunning\tUp 1 hour\t\n";
    let containers = parse_containers(output);
    assert_eq!(containers.len(), 2);
    assert_eq!(containers[0].id, "abc123def456");
    assert_eq!(containers[0].name, "web");
    assert_eq!(containers[0].state, "running");
    assert_eq!(
        containers[0].ports,
        "0.0.0.0:8080->80/tcp, [::]:8080->80/tcp"
    );
    assert_eq!(containers[1].target(), "api");
    assert!(containers[1].ports.is_empty());
}

#[test]
fn filters_containers_by_name_state_image_and_port() {
    let containers = parse_containers(
        "aaa\tweb\tnginx\trunning\tUp 1 hour\t8080->80/tcp\n\
         bbb\tdb\tpostgres\texited\tExited (0)\t5432/tcp\n",
    );
    assert_eq!(filter_containers(&containers, "WEB")[0].name, "web");
    assert_eq!(filter_containers(&containers, "postgres")[0].name, "db");
    assert_eq!(filter_containers(&containers, "8080")[0].name, "web");
    assert_eq!(filter_containers(&containers, "exited")[0].name, "db");
    assert_eq!(filter_containers(&containers, "  ").len(), 2);
    assert!(filter_containers(&containers, "missing").is_empty());
}

#[test]
fn detects_missing_and_installed_cli_tools_from_path() {
    let dir = std::env::temp_dir().join(format!(
        "repterm-container-path-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test").len()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = std::ffi::OsString::from(&dir);
    assert!(available_container_clis_in(Some(&path)).is_empty());
    assert!(missing_container_tools_message(&[]).is_some());
    assert!(missing_container_tools_message(&[ContainerCli::Docker]).is_none());
    assert!(find_in_path("missing-tool", Some(&path)).is_none());

    let docker = dir.join("docker");
    std::fs::write(&docker, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        available_container_clis_in(Some(&path)),
        vec![ContainerCli::Docker]
    );
    assert!(find_in_path("docker", Some(&path)).is_some());
    assert!(find_in_path("docker", None).is_none());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn container_target_validation_rejects_flags_and_shell_metacharacters() {
    assert!(valid_container_target("web"));
    assert!(valid_container_target("abc123_def-4.5"));
    assert!(!valid_container_target(""));
    assert!(!valid_container_target("-flag"));
    assert!(!valid_container_target("--privileged"));
    assert!(!valid_container_target("bad name"));
    assert!(!valid_container_target("web;rm -rf /"));
    assert!(!valid_container_target("web$(id)"));
    assert!(!valid_container_target("../../etc/passwd"));
    assert!(!valid_container_target("a..b"));
}

#[test]
fn container_commands_use_validated_targets_and_quote_display_output() {
    let cli = ContainerCli::Podman;
    assert_eq!(
        container_logs_command(cli, "web").unwrap().display(),
        "podman logs --follow --tail 200 web"
    );
    assert_eq!(
        container_exec_command(cli, "web").unwrap().display(),
        "podman exec -it web /bin/sh"
    );
    assert_eq!(
        container_action_command(cli, ContainerAction::Restart, "web")
            .unwrap()
            .display(),
        "podman restart web"
    );
    assert_eq!(
        container_action_command(ContainerCli::Docker, ContainerAction::Remove, "web")
            .unwrap()
            .display(),
        "docker rm web"
    );
    assert!(container_logs_command(cli, "web; id").is_none());
    assert!(container_exec_command(cli, "-x").is_none());
    assert!(container_action_command(cli, ContainerAction::Stop, "").is_none());
    // Shell display must quote values that are not plain words.
    assert_eq!(shell_quote("it's a target"), "'it'\\''s a target'");
}

#[test]
fn parses_kube_config_context_and_namespace_with_default_fallback() {
    let output = r#"{
        "current-context": "prod-cluster",
        "contexts": [
            {"name": "other", "context": {"namespace": "staging"}},
            {"name": "prod-cluster", "context": {"cluster": "prod", "namespace": "payments"}}
        ]
    }"#;
    let target = parse_kube_config(output).unwrap();
    assert_eq!(target.context, "prod-cluster");
    assert_eq!(target.namespace, "payments");

    let default =
        parse_kube_config(r#"{"current-context":"dev","contexts":[{"name":"dev","context":{}}]}"#)
            .unwrap();
    assert_eq!(default.namespace, "default");

    assert!(parse_kube_config("{}").is_err());
    assert!(parse_kube_config("not json").is_err());
    assert!(parse_kube_config(r#"{"current-context":"bad context","contexts":[]}"#).is_err());
    assert!(parse_kube_config(
        r#"{"current-context":"dev","contexts":[{"name":"dev","context":{"namespace":"Bad_NS"}}]}"#
    )
    .is_err());
}

#[test]
fn parses_pods_json_with_ready_counts_restarts_and_node() {
    let output = r#"{
        "items": [
            {
                "metadata": {"name": "web-0", "namespace": "payments"},
                "spec": {"containers": [{"name": "web"}, {"name": "sidecar"}], "nodeName": "node-a"},
                "status": {
                    "phase": "Running",
                    "containerStatuses": [
                        {"ready": true, "restartCount": 2},
                        {"ready": false, "restartCount": 1}
                    ]
                }
            },
            {"metadata": {"name": "lonely"}, "status": {}},
            {"status": {"phase": "Running"}}
        ]
    }"#;
    let pods = parse_pods(output).unwrap();
    assert_eq!(pods.len(), 2);
    assert_eq!(pods[0].name, "web-0");
    assert_eq!(pods[0].ready, "1/2");
    assert_eq!(pods[0].restarts, 3);
    assert_eq!(pods[0].node, "node-a");
    assert_eq!(pods[1].phase, "Unknown");
    assert_eq!(pods[1].ready, "0/0");
    assert!(parse_pods("{}").is_err());
    assert!(parse_pods("not json").is_err());
    assert_eq!(filter_pods(&pods, "node-a").len(), 1);
}

#[test]
fn kube_commands_validate_names_and_keep_context_and_namespace_explicit() {
    let target = KubeTarget {
        context: "prod#blue".to_owned(),
        namespace: "payments".to_owned(),
    };
    assert_eq!(
        list_pods_command(&target).unwrap().display(),
        "kubectl get pods --request-timeout=10s --context 'prod#blue' --namespace payments --output json"
    );
    assert_eq!(
        kube_logs_command(&target, "web-0").unwrap().display(),
        "kubectl logs --follow --tail=200 --context 'prod#blue' --namespace payments web-0"
    );
    assert_eq!(
        kube_exec_command(&target, "web-0").unwrap().display(),
        "kubectl exec -it --context 'prod#blue' --namespace payments web-0 -- /bin/sh"
    );
    assert!(kube_logs_command(&target, "web; id").is_none());
    assert!(kube_exec_command(&target, "-web").is_none());
    assert!(valid_kube_namespace("payments"));
    assert!(!valid_kube_namespace("Payments"));
    assert!(!valid_kube_namespace("bad_namespace"));
    assert!(!valid_kube_namespace("-bad"));
    assert!(valid_kube_namespace("team--one"));
    assert!(!valid_kube_context("bad context"));
    assert!(!valid_kube_context("ctx;id"));
    assert!(!valid_kube_target(&KubeTarget {
        context: "ok".to_owned(),
        namespace: "BAD".to_owned(),
    }));
    let invalid = KubeTarget {
        context: "ok".to_owned(),
        namespace: "BAD".to_owned(),
    };
    assert!(list_pods_command(&invalid).is_none());
    assert!(list_pods(&invalid).is_err());
}

#[cfg(unix)]
#[test]
fn successful_command_output_keeps_stdout_separate_from_stderr() {
    let spec = CommandSpec {
        program: "sh".to_owned(),
        args: vec![
            "-c".to_owned(),
            r#"printf '{"items":[]}'; printf 'warning: insecure kubeconfig\n' >&2"#.to_owned(),
        ],
    };
    let output = output_with_timeout(&spec, Duration::from_secs(5)).unwrap();
    assert!(output.success);
    assert_eq!(output.text, r#"{"items":[]}"#);
    assert!(parse_pods(&output.text).is_ok());

    let failing = CommandSpec {
        program: "sh".to_owned(),
        args: vec![
            "-c".to_owned(),
            "printf 'stdout'; printf 'stderr detail' >&2; exit 1".to_owned(),
        ],
    };
    let output = output_with_timeout(&failing, Duration::from_secs(5)).unwrap();
    assert!(!output.success);
    assert!(output.text.contains("stdout"));
    assert!(output.text.contains("stderr detail"));
}
