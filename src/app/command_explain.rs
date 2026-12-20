//! Local, offline command explanations from installed man pages and tldr cache.
//!
//! The panel never executes the selected command and never calls a network
//! service. AI explanation stays a separate explicit button that opens the
//! regular chat composer.

use super::App;
use crate::manpages::{self, DocSource, ExplainError, Explanation};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender};

type LookupResult = Result<Explanation, ExplainError>;

pub(super) struct CommandExplainState {
    pub(super) open: bool,
    input: String,
    focus: bool,
    loading: bool,
    seq: u64,
    result: Option<LookupResult>,
    tx: Sender<(u64, LookupResult)>,
    rx: Receiver<(u64, LookupResult)>,
}

impl CommandExplainState {
    pub(super) fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            open: false,
            input: String::new(),
            focus: false,
            loading: false,
            seq: 0,
            result: None,
            tx,
            rx,
        }
    }
}

impl App {
    pub(super) fn open_command_explain(&mut self, ctx: &egui::Context) {
        self.picker = None;
        self.ssh_picker = None;
        self.palette.open = false;
        self.history.palette.open = false;
        self.system.open = false;
        self.ports.open = false;
        self.containers.open = false;
        if self.search.open {
            self.search.close();
        }
        let selection = self
            .tabs
            .active_tab_mut()
            .map(|tab| tab.backend_mut().selectable_content())
            .unwrap_or_default();
        let selected = selection.trim();
        self.command_explain.open = true;
        self.command_explain.seq = self.command_explain.seq.wrapping_add(1);
        self.command_explain.loading = false;
        if selected.is_empty() {
            self.command_explain.result = None;
            self.command_explain.focus = true;
        } else {
            self.command_explain.input = selected.to_owned();
            self.command_explain.focus = false;
            self.start_command_explain(ctx);
        }
        ctx.request_repaint();
    }

    fn start_command_explain(&mut self, ctx: &egui::Context) {
        let input = self.command_explain.input.trim().to_owned();
        if input.is_empty() {
            self.command_explain.seq = self.command_explain.seq.wrapping_add(1);
            self.command_explain.loading = false;
            self.command_explain.result = Some(Err(ExplainError::EmptyInput));
            ctx.request_repaint();
            return;
        }
        let seq = self.command_explain.seq.wrapping_add(1);
        self.command_explain.seq = seq;
        self.command_explain.loading = true;
        self.command_explain.result = None;
        self.command_explain.focus = false;
        let tx = self.command_explain.tx.clone();
        let repaint_ctx = ctx.clone();
        let submit = self.jobs.submit(move |cancel| {
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let result = manpages::lookup_command(&input);
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let _ = tx.send((seq, result));
            repaint_ctx.request_repaint();
        });
        if let Err(err) = submit {
            log::warn!("local command lookup not queued: {err}");
            self.command_explain.loading = false;
            self.command_explain.result = Some(Err(ExplainError::Failed(err.to_string())));
        }
        ctx.request_repaint();
    }

    pub(super) fn poll_command_explain(&mut self, ctx: &egui::Context) {
        let results: Vec<(u64, LookupResult)> =
            std::iter::from_fn(|| self.command_explain.rx.try_recv().ok()).collect();
        for (seq, result) in results {
            if seq != self.command_explain.seq {
                continue;
            }
            self.command_explain.loading = false;
            self.command_explain.result = Some(result);
            ctx.request_repaint();
        }
    }

    pub(super) fn show_command_explain(&mut self, ctx: &egui::Context) {
        if !self.command_explain.open {
            return;
        }
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.command_explain.open = false;
            return;
        }
        let theme = self.theme.clone();
        let mut open = true;
        let mut close = false;
        let mut submit = false;
        let mut ask_ai = false;
        let mut input = self.command_explain.input.clone();
        let focus = self.command_explain.focus;
        let loading = self.command_explain.loading;
        let result = self.command_explain.result.clone();

        super::viewport::fit_window(
            egui::Window::new("Local command help")
                .id(egui::Id::unique("repterm-command-explain-panel"))
                .open(&mut open)
                .resizable(true),
            ctx,
            [720.0, 520.0],
            [460.0, 200.0],
        )
            .show(ctx, |ui| {
                egui::Panel::bottom("command-explain-footer")
                    .frame(egui::Frame::NONE)
                    .show_separator_line(false)
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Close").clicked() {
                                close = true;
                            }
                            if !input.trim().is_empty()
                                && ui
                                    .button("Ask AI…")
                                    .on_hover_text(
                                        "Opens the separate AI chat with this command prefilled; nothing is sent until you send the message",
                                    )
                                    .clicked()
                            {
                                ask_ai = true;
                            }
                        });
                        ui.add_space(2.0);
                    });
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        ui.weak(
                            "Looks up installed man pages and an optional offline tldr cache. It never runs the command or sends input over the network.",
                        );
                        ui.horizontal_wrapped(|ui| {
                            let input_width = (ui.available_width() - 110.0).clamp(120.0, 380.0);
                            let edit = ui.add(
                                egui::TextEdit::singleline(&mut input)
                                    .hint_text("Command to look up, e.g. grep -n")
                                    .desired_width(input_width),
                            );
                            if focus {
                                edit.request_focus();
                            }
                            let enter = edit.lost_focus()
                                && ui.input_mut(|i| {
                                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                                });
                            if ui.button("Explain locally").clicked() || enter {
                                submit = true;
                            }
                            if loading {
                                ui.spinner();
                                ui.weak("Reading local documentation…");
                            }
                        });
                        ui.separator();
                        match result.as_ref() {
                            Some(Ok(explanation)) => {
                                ui.horizontal_wrapped(|ui| {
                                    ui.strong(&explanation.command);
                                    ui.weak(source_label(explanation));
                                });
                                if let Some(title) = explanation.title.as_deref() {
                                    ui.label(title);
                                }
                                ui.separator();
                                egui::ScrollArea::vertical()
                                    .id_salt("command-explain-output")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&explanation.body).monospace(),
                                            )
                                            .wrap(),
                                        );
                                    });
                            }
                            Some(Err(error)) => {
                                ui.colored_label(theme.del(), error.guidance());
                                ui.add_space(6.0);
                                ui.weak(
                                    "Man pages and tldr caches are read locally. Use the separate Ask AI action if you want an online explanation.",
                                );
                            }
                            None if loading => {
                                ui.weak("Looking up the command locally…");
                            }
                            None => {
                                ui.weak(
                                    "Select a command in the terminal and open this panel, or type a command above, then choose Explain locally.",
                                );
                            }
                        }
                    });
            });

        self.command_explain.input = input;
        if focus {
            self.command_explain.focus = false;
        }
        if submit {
            self.start_command_explain(ctx);
        }
        if ask_ai {
            let prompt = format!(
                "Explain this shell command and its flags: {}",
                self.command_explain.input.trim()
            );
            if let Some(chat) = self.chat_mut() {
                chat.input = prompt;
            }
            self.command_explain.open = false;
            self.open_chat(ctx);
        }
        if close {
            self.command_explain.open = false;
        }
        if !open {
            self.command_explain.open = false;
        }
    }
}

fn source_label(explanation: &Explanation) -> String {
    let source = match explanation.source {
        DocSource::Man => "man page",
        DocSource::Tldr => "tldr cache",
    };
    match explanation.version.as_deref() {
        Some(version) => format!("Source: {source} ({version})"),
        None => format!("Source: {source}"),
    }
}
