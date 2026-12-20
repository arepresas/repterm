use super::{ContainerState, PanelEvents, PendingAction, PendingRun};
use crate::containers;
use crate::theme::Theme;

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut ContainerState,
    theme: &Theme,
    events: &mut PanelEvents,
) {
    if let Some(err) = &state.kube_error {
        ui.colored_label(theme.del(), err);
        if !containers::kubectl_available() {
            ui.weak(
                "The Kubernetes tab reads the active kubeconfig context and namespace, then lists pods with kubectl.",
            );
        }
        return;
    }
    let Some(target) = state.kube.clone() else {
        if state.kube_loading {
            ui.weak("Loading Kubernetes context…");
        } else {
            ui.weak("Choose Refresh to read the active Kubernetes context and pods.");
        }
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong("Context");
        ui.monospace(&target.context);
        ui.strong("Namespace");
        ui.monospace(&target.namespace);
        if state.kube_loading {
            ui.spinner();
        }
    });
    ui.weak("Actions always include this context and namespace explicitly.");
    ui.horizontal_wrapped(|ui| {
        ui.label("Filter");
        let width = ui.available_width().min(240.0);
        ui.add(
            egui::TextEdit::singleline(&mut state.pod_filter)
                .hint_text("pod, phase or node")
                .desired_width(width),
        );
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Pod");
        let width = ui.available_width().min(220.0);
        ui.add(
            egui::TextEdit::singleline(&mut state.pod_input)
                .hint_text("pod name")
                .desired_width(width),
        );
        let pod_valid =
            containers::valid_kube_pod(&state.pod_input) && containers::valid_kube_target(&target);
        if ui
            .add_enabled(pod_valid, egui::Button::new("Shell"))
            .on_hover_text("Opens an interactive shell in a new tab after confirmation")
            .clicked()
        {
            let pod = state.pod_input.trim().to_owned();
            if let Some(spec) = containers::kube_exec_command(&target, &pod) {
                events.pending = Some(PendingAction {
                    spec,
                    label: format!("Open shell in pod {pod}"),
                    target: format!(
                        "context {} · namespace {} · pod {}",
                        target.context, target.namespace, pod
                    ),
                    effect: "Opens an interactive shell in a new repterm tab.".to_owned(),
                    run: PendingRun::OpenTab {
                        title: format!("kube: {pod}"),
                    },
                });
            }
        }
        if ui
            .add_enabled(pod_valid, egui::Button::new("Logs"))
            .on_hover_text("Opens streaming logs in a new repterm tab")
            .clicked()
        {
            let pod = state.pod_input.trim().to_owned();
            if let Some(spec) = containers::kube_logs_command(&target, &pod) {
                events.open_tab = Some((format!("kubectl logs: {pod}"), spec.display()));
            }
        }
    });
    if !state.pod_input.trim().is_empty() && !containers::valid_kube_pod(&state.pod_input) {
        ui.colored_label(
            theme.warn(),
            "Enter a valid pod name (lowercase letters, digits, '-' or '.'), or select one below.",
        );
    }
    if let Some(err) = &state.pods_error {
        ui.colored_label(theme.del(), err);
    }
    ui.separator();
    let filtered = containers::filter_pods(&state.pods, &state.pod_filter);
    if state.kube_loading && state.pods.is_empty() {
        ui.weak("Loading pods…");
    } else if filtered.is_empty() {
        ui.weak(if state.pods.is_empty() {
            format!("No pods reported in namespace {}.", target.namespace)
        } else {
            "No pods match the filter.".to_owned()
        });
    } else {
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.weak("NAME                            PHASE      READY   RESTARTS  NODE");
        });
        egui::ScrollArea::both()
            .id_salt("kube-pod-list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for pod in filtered {
                    let selected = state.pod_input.trim() == pod.name;
                    let label = format!(
                        "{:<30}  {:<9}  {:<5}  {:>8}  {}",
                        pod.name, pod.phase, pod.ready, pod.restarts, pod.node
                    );
                    let response =
                        ui.selectable_label(selected, egui::RichText::new(label).monospace());
                    if response.clicked() {
                        events.select_pod = Some(pod.name.clone());
                    }
                    response.on_hover_text(format!(
                        "namespace {} · pod {} · phase {} · ready {} · restarts {} · node {}",
                        pod.namespace, pod.name, pod.phase, pod.ready, pod.restarts, pod.node
                    ));
                }
            });
    }
}
