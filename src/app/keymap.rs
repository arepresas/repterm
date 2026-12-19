use super::titles::tab_label;
use crate::events::Action;
use crate::tabs::Tabs;
use crate::theme::Theme;
use alacritty_terminal::event::WindowSize;
use alacritty_terminal::term::ClipboardType;
use alacritty_terminal::vte::ansi::{self, NamedColor, Rgb};
use egui_term::{
    BackendCommand, Binding, BindingAction, InputKind, TerminalBackend, TerminalMode, TerminalTheme,
};

pub(super) fn close_tab(ctx: &egui::Context, tabs: &mut Tabs, id: u64) -> bool {
    tabs.remove(id);
    if tabs.is_empty() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        true
    } else {
        false
    }
}

pub(super) fn close_pane(ctx: &egui::Context, tabs: &mut Tabs, id: u64) -> bool {
    tabs.close_pane(id);
    if tabs.is_empty() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        true
    } else {
        false
    }
}

pub(super) fn apply_action(
    action: Action,
    ctx: &egui::Context,
    tab_id: u64,
    tabs: &mut Tabs,
    theme: &Theme,
) -> bool {
    match action {
        Action::Close => {
            // A remote tab stays open when SSH exits so the failure output and
            // disconnect label remain visible; the user closes it explicitly.
            if tabs.pane_remote(tab_id).is_some() {
                tabs.mark_pane_exited(tab_id, None);
                return false;
            }
            if close_pane(ctx, tabs, tab_id) {
                return true;
            }
        }
        Action::SetTitle(title) => {
            if let Some(remote) = tabs.pane_remote(tab_id).cloned() {
                if remote.marker_channel {
                    if let Some(marker) = crate::ssh::parse_title_marker(&title) {
                        match marker {
                            crate::ssh::RemoteMarker::Shell(shell) => {
                                match crate::ssh::remote_marker_setup_command(&shell) {
                                    Some(setup) => {
                                        if let Some(pane) = tabs.pane_mut(tab_id) {
                                            if !pane.notification_hooks {
                                                pane.backend.process_command(
                                                    BackendCommand::Write(setup.into_bytes()),
                                                );
                                                pane.notification_hooks = true;
                                            }
                                        }
                                    }
                                    None => log::warn!(
                                        "remote shell {shell} does not support repterm markers"
                                    ),
                                }
                                // The probe is answered even for unsupported
                                // shells; retrying would only echo more input.
                                tabs.mark_remote_probe_answered(tab_id);
                            }
                            crate::ssh::RemoteMarker::Cwd(cwd) => {
                                tabs.set_remote_cwd(tab_id, cwd);
                                if tabs.active_pane_id() == Some(tab_id) {
                                    if let Some(title) = tabs.pane_title(tab_id) {
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                                            format!("{} — {title}", remote.label()),
                                        ));
                                    }
                                }
                            }
                            marker => {
                                tabs.append_remote_marker(tab_id, &marker);
                            }
                        }
                        return false;
                    }
                }
                if let Some(cwd) = crate::ssh::remote_cwd_from_title(&title) {
                    tabs.set_remote_cwd(tab_id, cwd);
                }
                let display = tab_label(&title);
                if tabs.set_pane_title(tab_id, display) && tabs.active_pane_id() == Some(tab_id) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                        "{} — {title}",
                        remote.label()
                    )));
                }
                return false;
            }
            let home = std::env::var("HOME").ok();
            if let Some(cwd) = super::titles::pane_cwd_from_title(&title, home.as_deref())
                .filter(|path| path.is_dir())
            {
                if let Some(pane) = tabs.pane_mut(tab_id) {
                    pane.cwd = Some(cwd);
                }
            }
            if tabs.set_pane_title(tab_id, tab_label(&title)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
            }
        }
        Action::ResetTitle => {
            if tabs.pane_remote(tab_id).is_some() {
                // The tab row already prefixes "ssh <label>"; putting the
                // label in the pane title too would show the host twice.
                if tabs.set_pane_title(tab_id, "shell".to_owned()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title("repterm".to_owned()));
                }
                return false;
            }
            if tabs.set_pane_title(tab_id, "shell".to_owned()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title("repterm".to_owned()));
            }
        }
        Action::WriteToPty(bytes) => {
            if let Some(pane) = tabs.pane_mut(tab_id) {
                pane.backend.process_command(BackendCommand::Write(bytes));
            }
        }
        Action::StoreClipboard(text) => ctx.copy_text(text),
        Action::LoadClipboard(kind, formatter) => {
            if kind == ClipboardType::Selection {
                log::debug!("selection clipboard requested; using system clipboard");
            }
            let text = read_clipboard().unwrap_or_else(|err| {
                log::warn!("clipboard read failed: {err}");
                String::new()
            });
            if let Some(pane) = tabs.pane_mut(tab_id) {
                write_response(&mut pane.backend, formatter(&text));
            }
        }
        Action::RespondColor(index, formatter) => {
            log::debug!("color request for index {index}");
            let theme = theme.terminal_theme();
            if let Some(pane) = tabs.pane_mut(tab_id) {
                write_response(&mut pane.backend, formatter(terminal_color(index, &theme)));
            }
        }
        Action::RespondSize(formatter) => {
            if let Some(pane) = tabs.pane_mut(tab_id) {
                write_response(&mut pane.backend, formatter(default_window_size()));
            }
        }
        Action::ChildExited(code) => {
            log::debug!("pane {tab_id} shell exited with code {code:?}");
            tabs.mark_pane_exited(tab_id, code);
        }
        Action::Ignore => {}
    }
    false
}

fn write_response(backend: &mut TerminalBackend, response: String) {
    backend.process_command(BackendCommand::Write(response.into_bytes()));
}

pub(super) fn read_clipboard() -> Result<String, arboard::Error> {
    arboard::Clipboard::new()?.get_text()
}

fn terminal_color(index: usize, theme: &TerminalTheme) -> Rgb {
    let color = match index {
        i if i == NamedColor::Foreground as usize => {
            theme.get_color(ansi::Color::Named(NamedColor::Foreground))
        }
        i if i == NamedColor::Background as usize => {
            theme.get_color(ansi::Color::Named(NamedColor::Background))
        }
        i if i == NamedColor::Cursor as usize => {
            theme.get_color(ansi::Color::Named(NamedColor::White))
        }
        0..=255 => theme.get_color(ansi::Color::Indexed(index as u8)),
        _ => theme.get_color(ansi::Color::Named(NamedColor::Background)),
    };
    Rgb {
        r: color.r(),
        g: color.g(),
        b: color.b(),
    }
}

fn default_window_size() -> WindowSize {
    WindowSize {
        num_lines: 50,
        num_cols: 80,
        cell_width: 1,
        cell_height: 1,
    }
}
/// eframe clipboard shortcuts are disabled so Ctrl+C/V/X reach the PTY.
/// Rebuild the clipboard shortcuts with Ctrl+Shift, scoped by focus.
pub(super) fn clipboard_shortcut_events(
    events: Vec<egui::Event>,
    terminal_focused: bool,
    clipboard_text: Option<String>,
) -> Vec<egui::Event> {
    let has_paste_event = events
        .iter()
        .any(|event| matches!(event, egui::Event::Paste(_)));
    let mut clipboard_used = false;
    let mut normalized = Vec::with_capacity(events.len());

    for event in events {
        if let Some(key) = primary_shift_key(&event) {
            match key {
                egui::Key::C => {
                    normalized.push(egui::Event::Copy);
                    continue;
                }
                egui::Key::V => {
                    if let Some(text) = clipboard_text
                        .as_ref()
                        .filter(|_| !has_paste_event && !clipboard_used)
                    {
                        normalized.push(if terminal_focused {
                            egui::Event::Text(text.clone())
                        } else {
                            egui::Event::Paste(text.clone())
                        });
                        clipboard_used = true;
                    }
                    continue;
                }
                egui::Key::X => {
                    // egui_term bindings require exact modifiers, so a shifted
                    // Key::X would be ignored; send the Ctrl+X byte directly.
                    normalized.push(if terminal_focused {
                        egui::Event::Text("\x18".to_owned())
                    } else {
                        egui::Event::Cut
                    });
                    continue;
                }
                _ => {}
            }
        }
        normalized.push(match event {
            egui::Event::Paste(text) if terminal_focused => egui::Event::Text(text),
            other => other,
        });
    }

    normalized
}

fn primary_shift_key(event: &egui::Event) -> Option<egui::Key> {
    match event {
        egui::Event::Key {
            key: key @ (egui::Key::C | egui::Key::V | egui::Key::X),
            pressed: true,
            modifiers,
            ..
        } if modifiers.shift
            && (modifiers.ctrl || modifiers.mac_cmd || modifiers.command)
            && !modifiers.alt =>
        {
            Some(*key)
        }
        _ => None,
    }
}

pub(super) fn is_clipboard_paste_shortcut(event: &egui::Event) -> bool {
    primary_shift_key(event) == Some(egui::Key::V)
}
pub(super) fn ctrl_backspace_bindings() -> Vec<(Binding<InputKind>, BindingAction)> {
    vec![(
        Binding {
            target: InputKind::KeyCode(egui::Key::Backspace),
            modifiers: egui::Modifiers::CTRL,
            terminal_mode_include: TerminalMode::empty(),
            terminal_mode_exclude: TerminalMode::empty(),
        },
        BindingAction::Esc("\x1b\x7f".to_owned()),
    )]
}

#[cfg(test)]
mod tests {
    use super::{clipboard_shortcut_events, ctrl_backspace_bindings};
    use egui_term::{BindingAction, InputKind, TerminalTheme};
    #[test]
    fn color_requests_use_terminal_palette() {
        use alacritty_terminal::vte::ansi::NamedColor;

        let theme = TerminalTheme::default();
        let background = super::terminal_color(NamedColor::Background as usize, &theme);
        assert_eq!(
            (background.r, background.g, background.b),
            (0x18, 0x18, 0x18)
        );

        let foreground = super::terminal_color(NamedColor::Foreground as usize, &theme);
        assert_eq!(
            (foreground.r, foreground.g, foreground.b),
            (0xd8, 0xd8, 0xd8)
        );

        let red = super::terminal_color(1, &theme);
        assert_eq!((red.r, red.g, red.b), (0xac, 0x42, 0x42));
    }
    fn ctrl_event(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                ctrl: true,
                command: true,
                ..Default::default()
            },
        }
    }

    fn ctrl_shift_event(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                ctrl: true,
                shift: true,
                command: true,
                ..Default::default()
            },
        }
    }

    #[test]
    fn plain_ctrl_keys_reach_the_terminal() {
        let events = vec![
            ctrl_event(egui::Key::X),
            ctrl_event(egui::Key::C),
            ctrl_event(egui::Key::V),
        ];

        let events = clipboard_shortcut_events(events, true, None);

        assert_eq!(
            events,
            vec![
                ctrl_event(egui::Key::X),
                ctrl_event(egui::Key::C),
                ctrl_event(egui::Key::V),
            ]
        );
    }

    #[test]
    fn ctrl_shift_c_becomes_copy() {
        let events = clipboard_shortcut_events(vec![ctrl_shift_event(egui::Key::C)], true, None);

        assert_eq!(events, vec![egui::Event::Copy]);
    }

    #[test]
    fn ctrl_shift_v_pastes_clipboard_text_in_terminal() {
        let events = clipboard_shortcut_events(
            vec![ctrl_shift_event(egui::Key::V)],
            true,
            Some("pwd".to_owned()),
        );

        assert_eq!(events, vec![egui::Event::Text("pwd".to_owned())]);
    }

    #[test]
    fn ctrl_shift_v_pastes_clipboard_text_in_chat() {
        let events = clipboard_shortcut_events(
            vec![ctrl_shift_event(egui::Key::V)],
            false,
            Some("pwd".to_owned()),
        );

        assert_eq!(events, vec![egui::Event::Paste("pwd".to_owned())]);
    }

    #[test]
    fn ctrl_shift_x_becomes_cut_in_chat_and_ctrl_x_byte_in_terminal() {
        let chat = clipboard_shortcut_events(vec![ctrl_shift_event(egui::Key::X)], false, None);
        let terminal = clipboard_shortcut_events(vec![ctrl_shift_event(egui::Key::X)], true, None);

        assert_eq!(chat, vec![egui::Event::Cut]);
        assert_eq!(terminal, vec![egui::Event::Text("\x18".to_owned())]);
    }

    #[test]
    fn explicit_paste_becomes_text_in_terminal_and_stays_paste_in_chat() {
        let terminal =
            clipboard_shortcut_events(vec![egui::Event::Paste("ls -la".to_owned())], true, None);
        let chat =
            clipboard_shortcut_events(vec![egui::Event::Paste("ls -la".to_owned())], false, None);

        assert_eq!(terminal, vec![egui::Event::Text("ls -la".to_owned())]);
        assert_eq!(chat, vec![egui::Event::Paste("ls -la".to_owned())]);
    }

    #[test]
    fn paste_event_wins_over_ctrl_shift_v_clipboard() {
        let events = clipboard_shortcut_events(
            vec![
                egui::Event::Paste("from-paste".to_owned()),
                ctrl_shift_event(egui::Key::V),
            ],
            true,
            Some("from-clipboard".to_owned()),
        );

        assert_eq!(events, vec![egui::Event::Text("from-paste".to_owned())]);
    }
    #[test]
    fn ctrl_backspace_sends_meta_backspace() {
        let bindings = ctrl_backspace_bindings();
        assert_eq!(bindings.len(), 1);
        assert_eq!(
            bindings[0].0.target,
            InputKind::KeyCode(egui::Key::Backspace)
        );
        assert_eq!(bindings[0].0.modifiers, egui::Modifiers::CTRL);
        assert_eq!(bindings[0].1, BindingAction::Esc("\x1b\x7f".to_owned()));
    }
}
