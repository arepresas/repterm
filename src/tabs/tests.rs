use super::*;

#[cfg(unix)]
#[test]
fn env_binary_ignores_relative_path_entries() {
    let relative_dir =
        PathBuf::from("target").join(format!("repterm-env-path-test-{}", std::process::id()));
    let relative_root = std::env::current_dir().unwrap().join(&relative_dir);
    std::fs::create_dir_all(&relative_root).unwrap();
    std::fs::write(relative_root.join("env"), "").unwrap();

    let absolute_dir =
        std::env::temp_dir().join(format!("repterm-env-path-abs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&absolute_dir);
    std::fs::create_dir_all(&absolute_dir).unwrap();
    let absolute_env = absolute_dir.join("env");
    std::fs::write(&absolute_env, "").unwrap();

    let path = std::env::join_paths([
        relative_dir.into_os_string(),
        absolute_dir.clone().into_os_string(),
    ])
    .unwrap();
    assert_eq!(
        Tabs::resolve_env_binary_in(Some(&path)),
        absolute_env.to_string_lossy()
    );

    let _ = std::fs::remove_dir_all(&relative_root);
    let _ = std::fs::remove_dir_all(&absolute_dir);
}

#[test]
fn no_tabs_left_means_no_active_tab() {
    assert_eq!(select_active_after_removal(&[], 0, Some(0)), None);
}

#[test]
fn history_input_is_disabled_in_tasks_and_full_screen_apps() {
    use alacritty_terminal::term::TermMode;
    assert!(history_input_allowed(false, TermMode::empty()));
    assert!(!history_input_allowed(true, TermMode::empty()));
    assert!(!history_input_allowed(false, TermMode::ALT_SCREEN));
}

#[test]
fn history_command_filter_skips_setup_and_empty_markers() {
    assert!(is_history_command("git status"));
    assert!(is_history_command(" secret"));
    assert!(!is_history_command("   "));
    assert!(!is_history_command("REPTERM_EVENTS=/tmp/events"));
    assert!(!is_history_command("__repterm_preexec"));
    assert!(is_history_command("printf __REPTERM_EXEC_BEGIN_"));
    assert!(!is_history_command(
        " builtin printf '\\n__REPTERM_EXEC_END_1__:%s\\n' \"$__repterm_status\""
    ));
    assert!(!is_history_command(
        " builtin cd -- '/tmp/repo' && eval 'git log'"
    ));
    assert!(!is_history_command(" __repterm_status=$?"));
    assert!(!is_history_command(" (exit \"$__repterm_status\")"));
    assert!(is_history_command("echo REPTERM_EVENTS"));
    assert!(is_history_command("echo __repterm_status=$?"));
    assert!(is_history_command("builtin cd -- /tmp && ls"));
    assert!(is_history_command("(exit 1)"));
}

#[test]
fn ghost_input_line_ignores_text_right_of_the_cursor() {
    let cells = vec![
        (0, 0, 'l', false),
        (0, 1, 's', false),
        (0, 2, ' ', false),
        (0, 20, 'm', false),
        (0, 21, 'a', false),
        (0, 22, 'i', false),
        (0, 23, 'n', false),
    ];
    assert_eq!(
        input_line_from_cells(0, 3, cells.clone(), true),
        Some("ls ".to_owned())
    );
    assert_eq!(
        input_line_from_cells(0, 3, cells, false),
        Some("ls ".to_owned())
    );
}

#[test]
fn ghost_input_line_rejects_text_at_the_cursor() {
    let cells = vec![
        (0, 0, 'l', false),
        (0, 1, 's', false),
        (0, 2, ' ', false),
        (0, 3, '-', false),
        (0, 4, 'l', false),
    ];
    assert_eq!(input_line_from_cells(0, 3, cells.clone(), true), None);
    // Ctrl+R still sees the text before the cursor while the user edits.
    assert_eq!(
        input_line_from_cells(0, 3, cells, false),
        Some("ls ".to_owned())
    );
}

#[test]
fn ghost_input_line_rejects_text_immediately_after_a_space_cursor() {
    // `git  status` with the cursor after the first space: the text after
    // the whitespace cell under the cursor is still mid-line editing.
    let cells = vec![
        (0, 0, 'g', false),
        (0, 1, 'i', false),
        (0, 2, 't', false),
        (0, 3, ' ', false),
        (0, 4, ' ', false),
        (0, 5, 's', false),
        (0, 6, 't', false),
    ];
    assert_eq!(input_line_from_cells(0, 4, cells, true), None);
}

#[test]
fn ghost_input_line_preserves_wide_chars() {
    // '日' occupies two cells; the spacer cell must not become an extra space.
    let cells = vec![
        (0, 0, 'e', false),
        (0, 1, 'c', false),
        (0, 2, 'h', false),
        (0, 3, 'o', false),
        (0, 4, ' ', false),
        (0, 5, '日', false),
        (0, 6, ' ', true),
    ];
    assert_eq!(
        input_line_from_cells(0, 7, cells, true).as_deref(),
        Some("echo 日")
    );
}

#[test]
fn input_line_ignores_other_rows() {
    let cells = vec![
        (0, 0, '$', false),
        (0, 1, ' ', false),
        (0, 2, 'l', false),
        (1, 0, 'g', false),
    ];
    assert_eq!(
        input_line_from_cells(0, 3, cells, true),
        Some("$ l".to_owned())
    );
}

#[test]
fn input_line_joins_wrapped_rows() {
    let cells = vec![
        (0, 0, '$', false),
        (0, 1, ' ', false),
        (0, 2, 'r', false),
        (0, 3, 'm', false),
        (0, 4, ' ', false),
        (1, 0, '-', false),
        (1, 1, 'r', false),
        (1, 2, 'f', false),
        (1, 3, ' ', false),
    ];
    assert_eq!(
        input_line_from_wrapped_cells(0, 1, 4, cells, true).as_deref(),
        Some("$ rm -rf ")
    );
}

#[test]
fn restore_clamps_saved_tab_and_pane_indices() {
    assert_eq!(restored_active_tab(5, 3), Some(2));
    assert_eq!(restored_active_tab(0, 0), None);
    assert_eq!(restored_active_pane(9, 4), 3);
    assert_eq!(restored_active_pane(0, 0), 0);
    assert!(can_add_pane(MAX_PANES - 1));
    assert!(!can_add_pane(MAX_PANES));
}

#[test]
fn restore_plan_keeps_saved_layout() {
    let cwd = std::env::temp_dir();
    let cwd_text = cwd.to_string_lossy().into_owned();
    let layout = PaneTree::even_split(SplitAxis::Horizontal, 2);
    let workspace = Workspace {
        tabs: vec![crate::persistence::TabSnapshot {
            cwd: Some(cwd_text.clone()),
            title: Some("backend".to_owned()),
            panes: vec![
                crate::persistence::PaneSnapshot {
                    cwd: None,
                    title: Some("editor".to_owned()),
                    ..crate::persistence::PaneSnapshot::default()
                },
                crate::persistence::PaneSnapshot {
                    cwd: Some(cwd_text),
                    title: None,
                    ..crate::persistence::PaneSnapshot::default()
                },
            ],
            layout: layout.clone(),
            active_pane: 9,
        }],
        active_tab: 4,
    };

    let plan = restore_plan(&workspace);
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].panes.len(), 2);
    assert_eq!(plan[0].panes[0].cwd.as_ref(), Some(&cwd));
    assert_eq!(plan[0].panes[0].title.as_deref(), Some("editor"));
    assert_eq!(plan[0].panes[1].cwd.as_ref(), Some(&cwd));
    assert_eq!(plan[0].active_pane, 1);
    assert_eq!(plan[0].layout, layout);
    assert_eq!(
        restored_active_tab(workspace.active_tab, plan.len()),
        Some(0)
    );
}

#[test]
fn restore_plan_repairs_invalid_tree_with_balanced_fallback() {
    let workspace = Workspace {
        tabs: vec![crate::persistence::TabSnapshot {
            panes: vec![
                crate::persistence::PaneSnapshot::default(),
                crate::persistence::PaneSnapshot::default(),
            ],
            layout: PaneTree::split(
                SplitAxis::Vertical,
                0.5,
                PaneTree::pane(0),
                PaneTree::pane(0),
            ),
            active_pane: 0,
            ..crate::persistence::TabSnapshot::default()
        }],
        active_tab: 0,
    };
    let plan = restore_plan(&workspace);
    assert_eq!(plan[0].layout, PaneTree::even_split(SplitAxis::Vertical, 2));
}

#[test]
fn restore_plan_keeps_live_session_for_local_panes_only() {
    let live = crate::live_session::LiveSession::new("repterm-1000-0000000000000001");
    let workspace = Workspace {
        tabs: vec![crate::persistence::TabSnapshot {
            panes: vec![
                crate::persistence::PaneSnapshot {
                    live_session: Some(live.clone()),
                    ..crate::persistence::PaneSnapshot::default()
                },
                crate::persistence::PaneSnapshot {
                    remote: Some(RemoteSession {
                        alias: "prod".to_owned(),
                        host_name: "prod.example.com".to_owned(),
                        ..RemoteSession::default()
                    }),
                    live_session: Some(live.clone()),
                    ..crate::persistence::PaneSnapshot::default()
                },
            ],
            layout: PaneTree::even_split(SplitAxis::Vertical, 2),
            active_pane: 0,
            ..crate::persistence::TabSnapshot::default()
        }],
        active_tab: 0,
    };
    let plan = restore_plan(&workspace);
    assert_eq!(plan[0].panes[0].live_session, Some(live));
    assert_eq!(plan[0].panes[1].live_session, None);
}

#[test]
fn restore_plan_keeps_mixed_tree_and_caps_panes() {
    let mut tree = PaneTree::pane(0);
    assert!(tree.split_pane(0, 1, SplitAxis::Vertical));
    assert!(tree.split_pane(1, 2, SplitAxis::Horizontal));
    assert!(tree.split_pane(2, 3, SplitAxis::Vertical));
    let workspace = Workspace {
        tabs: vec![crate::persistence::TabSnapshot {
            panes: vec![
                crate::persistence::PaneSnapshot::default(),
                crate::persistence::PaneSnapshot::default(),
                crate::persistence::PaneSnapshot::default(),
                crate::persistence::PaneSnapshot::default(),
                crate::persistence::PaneSnapshot::default(),
            ],
            layout: tree.clone(),
            active_pane: 2,
            ..crate::persistence::TabSnapshot::default()
        }],
        active_tab: 0,
    };
    let plan = restore_plan(&workspace);
    assert_eq!(plan[0].panes.len(), MAX_PANES);
    assert_eq!(plan[0].layout, tree);
    assert_eq!(plan[0].active_pane, 2);
}

#[test]
fn restore_plan_keeps_remote_panes_remote() {
    let workspace = Workspace {
        tabs: vec![crate::persistence::TabSnapshot {
            cwd: Some("/srv/app".to_owned()),
            title: Some("srv".to_owned()),
            panes: vec![crate::persistence::PaneSnapshot {
                cwd: Some("/srv/app".to_owned()),
                title: Some("srv".to_owned()),
                remote: Some(RemoteSession {
                    alias: "prod".to_owned(),
                    host_name: "prod.example.com".to_owned(),
                    marker_channel: true,
                    connected: true,
                    ..RemoteSession::default()
                }),
                ..crate::persistence::PaneSnapshot::default()
            }],
            layout: PaneTree::pane(0),
            active_pane: 0,
        }],
        active_tab: 0,
    };

    let plan = restore_plan(&workspace);
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].panes[0].cwd, None);
    assert_eq!(
        plan[0].panes[0]
            .remote
            .as_ref()
            .map(|remote| remote.alias.as_str()),
        Some("prod")
    );
}

#[test]
fn failed_restore_keeps_the_existing_tabs() {
    let mut tabs = Tabs::new();
    tabs.entries.insert(
        7,
        Tab {
            panes: Vec::new(),
            layout: PaneTree::default(),
            active_pane: 0,
            broadcast: false,
            chat_open: false,
        },
    );
    tabs.active = Some(7);

    let workspace = Workspace {
        tabs: vec![crate::persistence::TabSnapshot {
            panes: vec![crate::persistence::PaneSnapshot {
                cwd: None,
                title: Some("restored".to_owned()),
                ..crate::persistence::PaneSnapshot::default()
            }],
            ..crate::persistence::TabSnapshot::default()
        }],
        active_tab: 0,
    };
    let result = restore_transactional(&mut tabs, &workspace, false, |_, _, _, _, _| {
        Err("spawn failed".into())
    });

    assert!(result.is_err());
    assert_eq!(tabs.ids(), vec![7]);
    assert_eq!(tabs.active(), Some(7));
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
fn closing_a_pane_keeps_the_surviving_pane_active() {
    assert_eq!(active_pane_after_removal(2, 0, 2), 1);
    assert_eq!(active_pane_after_removal(1, 1, 2), 1);
    assert_eq!(active_pane_after_removal(0, 2, 2), 0);
    assert_eq!(active_pane_after_removal(2, 2, 2), 1);
    assert_eq!(active_pane_after_removal(0, 0, 0), 0);
}

#[test]
fn split_stops_at_the_pane_limit() {
    assert!(can_add_pane(0));
    assert!(can_add_pane(MAX_PANES - 1));
    assert!(!can_add_pane(MAX_PANES));
}

#[test]
fn closing_the_last_pane_removes_the_tab() {
    assert!(pane_close_removes_tab(1));
    assert!(!pane_close_removes_tab(2));
}

#[test]
fn broadcast_toggles_only_the_active_tab() {
    let mut tabs = Tabs::new();
    tabs.entries.insert(
        7,
        Tab {
            panes: Vec::new(),
            layout: PaneTree::default(),
            active_pane: 0,
            broadcast: false,
            chat_open: false,
        },
    );
    tabs.active = Some(7);

    assert!(!tabs.broadcast_active());
    assert!(tabs.toggle_broadcast());
    assert!(tabs.broadcast_active());
    assert!(!tabs.toggle_broadcast());
}

#[test]
fn chat_visibility_is_scoped_to_its_tab() {
    let tab = |chat_open| Tab {
        panes: Vec::new(),
        layout: PaneTree::default(),
        active_pane: 0,
        broadcast: false,
        chat_open,
    };
    let mut tabs = Tabs::new();
    tabs.entries.insert(1, tab(false));
    tabs.entries.insert(2, tab(false));
    tabs.active = Some(1);

    tabs.set_chat_open(true);
    assert!(tabs.chat_open());

    tabs.active = Some(2);
    assert!(!tabs.chat_open());

    tabs.set_chat_open(false);
    tabs.active = Some(1);
    assert!(tabs.chat_open());
}

#[test]
fn only_the_title_of_the_visible_pane_is_visible() {
    assert!(pane_title_visible(true, 1, 1));
    assert!(!pane_title_visible(true, 0, 1));
    assert!(!pane_title_visible(false, 1, 1));
}

fn temp_event_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "repterm-test-{}-{}-{}",
        name,
        std::process::id(),
        event_dir_suffix()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("events.osc")
}

fn running_task(started: Instant, command: &str) -> RunningTask {
    RunningTask {
        started,
        command: command.to_owned(),
        from_chat: false,
    }
}

#[test]
fn typing_after_the_finish_marker_keeps_the_prompt_invalid() {
    let marker = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
    let before = marker - Duration::from_secs(1);
    let after = marker + Duration::from_secs(1);
    // Input that happened during the command ends at a fresh prompt.
    assert!(!input_after_marker(Some(before), Some(marker), true));
    // Input at the new prompt must not be overwritten by exec.
    assert!(input_after_marker(Some(after), Some(marker), false));
    // Missing marker timing stays conservative.
    assert!(input_after_marker(Some(after), None, true));
    assert!(!input_after_marker(None, None, true));
}

#[test]
fn threshold_and_badge_decisions_cover_focus_and_elapsed() {
    let start = Instant::now();
    let threshold = Some(Duration::from_secs(30));

    // Below the threshold never produces a notification or badge.
    assert_eq!(
        evaluate_finished_task(
            &running_task(start, "make"),
            1,
            1,
            Some(0),
            start + Duration::from_secs(29),
            threshold,
            false,
        ),
        None
    );

    // A background success notifies and gets a success badge.
    let (task, badge) = evaluate_finished_task(
        &running_task(start, "make"),
        1,
        2,
        Some(0),
        start + Duration::from_secs(30),
        threshold,
        false,
    )
    .unwrap();
    assert_eq!(badge, Some(TaskBadge::Success));
    assert_eq!(task.elapsed, Duration::from_secs(30));
    assert!(!task.focused);

    // A background failure gets the failure badge.
    let (_, badge) = evaluate_finished_task(
        &running_task(start, "false"),
        1,
        1,
        Some(1),
        start + Duration::from_secs(45),
        threshold,
        false,
    )
    .unwrap();
    assert_eq!(badge, Some(TaskBadge::Failure));

    // A focused failure notifies but does not add a badge; the badge is
    // reserved for background tabs.
    let (task, badge) = evaluate_finished_task(
        &running_task(start, "false"),
        1,
        1,
        Some(1),
        start + Duration::from_secs(45),
        threshold,
        true,
    )
    .unwrap();
    assert!(task.focused);
    assert_eq!(badge, None);

    // A focused success needs no attention.
    assert_eq!(
        evaluate_finished_task(
            &running_task(start, "make"),
            1,
            1,
            Some(0),
            start + Duration::from_secs(45),
            threshold,
            true,
        ),
        None
    );

    // `Never` disables notifications even for long background failures.
    assert_eq!(
        evaluate_finished_task(
            &running_task(start, "make"),
            1,
            1,
            Some(1),
            start + Duration::from_secs(120),
            None,
            false,
        ),
        None
    );
}

#[test]
fn marker_reads_only_consume_new_bytes() {
    let path = temp_event_path("markers");
    std::fs::write(&path, b"\x1b]633;C;first\x07\x1b]633;D;0\x07").unwrap();
    let mut offset = 0;
    let mut buffer = MarkerBuffer::default();
    assert_eq!(
        read_markers_at(&path, &mut offset, &mut buffer),
        vec![
            CommandMarker::Started(Some("first".to_owned())),
            CommandMarker::Finished(Some(0)),
        ]
    );
    // A second poll at the same offset must not replay stale markers.
    assert!(read_markers_at(&path, &mut offset, &mut buffer).is_empty());

    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(b"\x1b]633;C;second\x07").unwrap();
    assert_eq!(
        read_markers_at(&path, &mut offset, &mut buffer),
        vec![CommandMarker::Started(Some("second".to_owned()))]
    );
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[test]
fn disabling_notifications_truncates_stale_markers() {
    let path = temp_event_path("truncate");
    std::fs::write(&path, b"\x1b]633;C;old\x07\x1b]633;D;0\x07").unwrap();
    let mut offset = 0;
    let mut buffer = MarkerBuffer::default();

    truncate_event_file(Some(&path), &mut offset, &mut buffer);

    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    assert_eq!(offset, 0);
    assert!(read_markers_at(&path, &mut offset, &mut buffer).is_empty());
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[cfg(unix)]
#[test]
fn event_directories_and_files_are_private() {
    use std::os::unix::fs::PermissionsExt;

    let path = prepare_event_file(7).unwrap();
    let dir = path.parent().unwrap();
    let dir_mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(file_mode, 0o600);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn removing_event_file_cleans_wrapper_files_and_directory() {
    let path = prepare_event_file(11).unwrap();
    let dir = path.parent().unwrap().to_path_buf();
    for name in [
        ".zshenv",
        ".zprofile",
        ".zshrc",
        ".repterm-ready",
        ".repterm-started",
        ".repterm-rc-started",
    ] {
        std::fs::write(dir.join(name), "wrapper").unwrap();
    }
    remove_event_file(&path);
    assert!(!dir.exists());
}

#[test]
fn persisted_hook_dir_name_cleans_previous_process_files() {
    let path = prepare_event_file(19).unwrap();
    let dir = path.parent().unwrap().to_path_buf();
    let name = hook_dir_name(Some(&path), None).expect("generated hook dir name");
    std::fs::write(dir.join(".zshrc"), "wrapper").unwrap();
    cleanup_hook_dir_name(&name);
    assert!(!dir.exists());

    let setup = prepare_spawn_setup("/bin/bash", None, &HashMap::new(), false, false);
    let setup_dir = setup.setup_dir.expect("private wrapper dir");
    let name = hook_dir_name(None, Some(&setup_dir)).expect("generated setup dir name");
    cleanup_hook_dir_name(&name);
    assert!(!setup_dir.exists());

    // Untrusted names never escape the runtime base.
    cleanup_hook_dir_name("../repterm-1-0000000000000000");
}

#[test]
fn spawn_setup_tracks_private_bash_wrapper_dir_for_cleanup() {
    let setup = prepare_spawn_setup("/bin/bash", None, &HashMap::new(), false, false);
    assert!(setup.setup_at_spawn);
    assert!(!setup.hooks_at_spawn);
    assert_eq!(setup.args.first().map(String::as_str), Some("--rcfile"));
    let dir = setup.setup_dir.expect("private wrapper dir");
    assert!(dir.join("bashrc.repterm").is_file());
    cleanup_pane_files(None, Some(&dir));
    assert!(!dir.exists());
}

#[test]
fn zsh_wrapper_is_skipped_when_project_env_unsets_zdotdir() {
    let path = temp_event_path("zdotdir-unset");
    let setup = prepare_spawn_setup("/bin/zsh", Some(&path), &HashMap::new(), true, false);
    assert!(!setup.setup_at_spawn);
    assert!(!setup.hooks_at_spawn);
    assert!(setup.pending_hooks.is_none());
    assert!(!setup.env.contains_key("ZDOTDIR"));
    assert!(!path.parent().unwrap().join(".zshenv").exists());
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[test]
fn zsh_wrapper_uses_project_home() {
    let path = temp_event_path("project-home");
    let env = HashMap::from([("HOME".to_owned(), "/project/home".to_owned())]);
    let setup = prepare_spawn_setup("/bin/zsh", Some(&path), &env, false, false);
    assert!(setup.setup_at_spawn);
    assert!(!setup.hooks_at_spawn);
    let marker = path.parent().unwrap().join(".repterm-ready");
    let started = path.parent().unwrap().join(".repterm-started");
    let rc_started = path.parent().unwrap().join(".repterm-rc-started");
    assert_eq!(
        setup.pending_hooks.as_ref().map(|pending| &pending.marker),
        Some(&marker)
    );
    assert_eq!(
        setup.pending_hooks.as_ref().map(|pending| &pending.started),
        Some(&started)
    );
    assert_eq!(
        setup
            .pending_hooks
            .as_ref()
            .map(|pending| &pending.rc_started),
        Some(&rc_started)
    );
    let zshenv = std::fs::read_to_string(path.parent().unwrap().join(".zshenv")).unwrap();
    assert!(zshenv.contains("__repterm_initial_zdotdir='/project/home'"));
    assert!(zshenv.contains("__repterm_zdotdir_was_set=0"));
    assert!(zshenv.contains("if [[ -o rcs ]]; then"));
    assert!(zshenv.contains(".repterm-started"));
    assert!(!zshenv.contains(".repterm-ready"));
    let zshrc = std::fs::read_to_string(path.parent().unwrap().join(".zshrc")).unwrap();
    let rc_started_at = zshrc.find(".repterm-rc-started").unwrap();
    let source_at = zshrc.find("source ").unwrap();
    assert!(rc_started_at < source_at);
    let hooks_at = zshrc.find("precmd_functions").unwrap();
    let ready_at = zshrc.find(".repterm-ready").unwrap();
    assert!(hooks_at < ready_at);
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[test]
fn zsh_wrapper_preserves_explicit_empty_zdotdir() {
    let env = HashMap::from([
        ("ZDOTDIR".to_owned(), String::new()),
        ("HOME".to_owned(), "/project/home".to_owned()),
    ]);
    let (initial, was_set) = initial_zdotdir(&env, false);
    assert_eq!(initial, PathBuf::new());
    assert!(was_set);

    let (initial, was_set) = initial_zdotdir(&env, true);
    assert_eq!(initial, PathBuf::new());
    assert!(was_set);
}

#[test]
fn zsh_wrapper_does_not_fall_back_to_parent_home_when_project_home_is_empty() {
    let env = HashMap::from([("HOME".to_owned(), String::new())]);
    let (initial, was_set) = initial_zdotdir(&env, false);
    assert_eq!(initial, PathBuf::new());
    assert!(!was_set);
}

fn hook_state(
    wrapper_started: bool,
    rc_started: bool,
    prompt_visible: bool,
    prompt_empty: bool,
    busy: bool,
    retries: u8,
) -> PendingHookState {
    PendingHookState {
        wrapper_started,
        rc_started,
        prompt_visible,
        prompt_empty,
        busy,
        retries,
    }
}

#[test]
fn pending_hooks_wait_for_deadline_and_choose_retry_or_fallback() {
    let start = Instant::now();
    let deadline = start + Duration::from_secs(2);

    // Before the deadline the pane waits for the scheduled check.
    assert_eq!(
        pending_hook_step(
            start + Duration::from_secs(1),
            deadline,
            hook_state(false, false, false, false, false, 0)
        ),
        PendingHookStep::Wait(Duration::from_secs(1))
    );

    // A slow zsh `.zshenv`/`.zprofile` startup never falls back while its
    // wrapper-started marker exists and no prompt is visible.
    assert_eq!(
        pending_hook_step(
            deadline,
            deadline,
            hook_state(true, false, false, false, false, u8::MAX)
        ),
        PendingHookStep::Retry
    );

    // A slow `.zshrc` that exposes an early prompt (instant prompt) must
    // still wait for hooks instead of injecting fallback setup mid-startup.
    assert_eq!(
        pending_hook_step(
            deadline,
            deadline,
            hook_state(true, true, true, true, false, 0)
        ),
        PendingHookStep::Retry
    );

    // When `.zshrc` never runs (RCS disabled in `.zshenv`/`.zprofile`), a
    // visible bare prompt installs the fallback after restoring ZDOTDIR.
    assert_eq!(
        pending_hook_step(
            deadline,
            deadline,
            hook_state(true, false, true, true, false, 0)
        ),
        PendingHookStep::Fallback
    );

    // A bypassed wrapper with a visible bare prompt installs the fallback as
    // soon as the deadline expires, even if a key press set input_since_finish.
    assert_eq!(
        pending_hook_step(
            deadline,
            deadline,
            hook_state(false, false, true, true, false, 0)
        ),
        PendingHookStep::Fallback
    );
    // A half-typed command or a full-screen app defers to avoid corrupting it.
    assert_eq!(
        pending_hook_step(
            deadline,
            deadline,
            hook_state(false, false, true, false, false, 0)
        ),
        PendingHookStep::Retry
    );
    assert_eq!(
        pending_hook_step(
            deadline,
            deadline,
            hook_state(false, false, true, true, true, 0)
        ),
        PendingHookStep::Retry
    );
    // No started marker and no recognized prompt still retries boundedly.
    assert_eq!(
        pending_hook_step(
            deadline,
            deadline,
            hook_state(false, false, false, false, false, 0)
        ),
        PendingHookStep::Retry
    );
    assert_eq!(
        pending_hook_step(
            deadline,
            deadline,
            hook_state(
                false,
                false,
                false,
                false,
                false,
                ZSH_WRAPPER_MAX_STARTUP_RETRIES
            )
        ),
        PendingHookStep::Fallback
    );
}

#[test]
fn prompt_state_uses_full_row_to_detect_partial_commands_right_of_cursor() {
    let bare = grid_content("user@host:~/repo$ ");
    assert_eq!(prompt_state(&bare), (true, true));

    // Cursor moved back to the prompt position while "git status" remains on
    // the right; the prefix still looks like a bare prompt, but the row does
    // not. The fallback must not overwrite the half-typed command.
    let partial = grid_content("user@host:~/repo$ git status\x1b[10D");
    assert_eq!(partial.grid.cursor.point.column.0, 18);
    assert_eq!(prompt_state(&partial), (true, false));

    let plain_partial = grid_content("user@host:~/repo$ git status");
    assert_eq!(prompt_state(&plain_partial), (true, false));
}

/// Builds renderable content by feeding text to a headless alacritty grid,
/// mirroring what the PTY parser sees between marker polls.
fn grid_content(text: &str) -> RenderableContent {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    let mut term = Term::new(Config::default(), &TermSize::new(40, 12), VoidListener);
    Processor::<StdSyncHandler>::new().advance(&mut term, text.as_bytes());
    RenderableContent {
        grid: term.grid().clone(),
        cursor: term.grid_mut().cursor_cell().clone(),
        ..RenderableContent::default()
    }
}

#[test]
fn fast_command_block_captures_output_after_poll_race() {
    // The command and its output are already on screen when the marker is
    // polled, so the cursor sits on the next prompt rather than at the
    // start of the output.
    let content =
        grid_content("user@host:~/repo$ printf 'one\\ntwo\\n'\r\none\r\ntwo\r\nuser@host:~/repo$ ");
    let end = content.grid.cursor.point.line.0;
    let command = "printf 'one\\ntwo\\n'";
    let from = block_start_line(&content, command, end);
    let output = clean_block_output(collect_block_lines(&content, from, end), command);

    assert!(from <= end, "start {from} must not be past end {end}");
    assert!(from < end, "capture must include the command output");
    assert!(output.contains("one"));
    assert!(output.contains("two"));
    assert!(
        !output.contains("printf"),
        "echo leaked into output: {output:?}"
    );
}

#[test]
fn next_command_bounds_the_previous_block() {
    // Both commands start and finish before the marker batch is polled. The
    // first block must stop before the second command's echo and output.
    let content = grid_content(concat!(
        "user@host:~/repo$ printf 'one\\n'\r\n",
        "one\r\n",
        "user@host:~/repo$ printf 'two\\n'\r\n",
        "two\r\n",
        "user@host:~/repo$ ",
    ));
    let cursor = content.grid.cursor.point.line.0;
    let first = "printf 'one\\n'";
    let second = "printf 'two\\n'";
    let from = block_start_line(&content, first, cursor);
    let (second_echo_start, _) = command_echo_lines(&content, second, cursor).unwrap();
    let end = block_end_line(&content, Some(second), cursor);
    let output = clean_block_output(collect_block_lines(&content, from, end), first);

    // The second command's echo row is excluded, so the previous block ends
    // one row before it rather than on it.
    assert_eq!(end, second_echo_start - 1);
    assert_eq!(output, "one");
    assert!(!output.contains("two"), "second output leaked: {output:?}");
    assert!(
        !output.contains(second),
        "second command echo leaked: {output:?}"
    );
}

#[test]
fn wrapped_command_echo_is_matched_and_excluded() {
    // The prompt plus command exceed the 40-column test terminal, so the
    // echo wraps onto a second row.
    let command = "printf 'wrapped-command-output\\n'";
    let content = grid_content(&format!(
        "user@host:~/repo$ {command}\r\nwrapped-command-output\r\nuser@host:~/repo$ "
    ));
    let cursor = content.grid.cursor.point.line.0;
    let (echo_start, echo_end) =
        command_echo_lines(&content, command, cursor).expect("wrapped echo should match");
    let from = block_start_line(&content, command, cursor);
    let output = clean_block_output(collect_block_lines(&content, from, cursor), command);

    assert!(echo_end > echo_start, "command should wrap in the grid");
    assert_eq!(from, echo_end + 1);
    assert!(from < cursor, "capture must include the command output");
    assert!(
        output.contains("wrapped-command-output"),
        "missing output: {output:?}"
    );
    assert!(
        !output.contains("printf"),
        "wrapped echo leaked into output: {output:?}"
    );
}

#[test]
fn prompt_like_output_is_kept_at_the_end() {
    let command = "printf '# comment\\n$ /bin/sh\\n'";
    let content = grid_content(&format!(
        "user@host:~/repo$ {command}\r\n# comment\r\n$ /bin/sh\r\nuser@host:~/repo$ "
    ));
    let cursor = content.grid.cursor.point.line.0;
    let from = block_start_line(&content, command, cursor);
    let output = clean_block_output(collect_block_lines(&content, from, cursor), command);

    assert!(output.contains("# comment"), "lost output: {output:?}");
    assert!(output.contains("$ /bin/sh"), "lost output: {output:?}");
    assert!(
        !output.contains("user@host"),
        "trailing prompt leaked: {output:?}"
    );
}

#[test]
fn prompt_like_output_is_not_a_command_echo() {
    assert!(!echoed_command("100% done", "done"));
    assert!(!echoed_command("a > b", "b"));
    assert!(echoed_command("➜  repo cargo test", "cargo test"));
    assert!(echoed_command("user@host:~/repo$ cargo test", "cargo test"));
    assert!(echoed_command("user@host ~> cargo test", "cargo test"));
}

#[test]
fn exec_wrapper_lines_do_not_create_command_blocks() {
    assert!(is_exec_wrapper_line(
        " builtin printf '\\n__REPTERM_EXEC_BEGIN_1__\\n'"
    ));
    assert!(is_exec_wrapper_line(" __repterm_status=$?"));
    assert!(is_exec_wrapper_line(
        " builtin printf '\\n__REPTERM_EXEC_END_1__:%s\\n' \"$__repterm_status\""
    ));
    assert!(is_exec_wrapper_line(" (exit \"$__repterm_status\")"));
    assert!(is_exec_wrapper_line(
        " builtin cd -- '/tmp/repo' && eval 'cargo test'"
    ));
    assert!(!is_exec_wrapper_line("cargo test"));
    assert!(!is_exec_wrapper_line("echo done"));
    assert!(!is_exec_wrapper_line("builtin cd -- /tmp && cargo test"));
    assert!(!is_exec_wrapper_line("(exit 1)"));
    assert!(!is_exec_wrapper_line("echo __REPTERM_EXEC_BEGIN_"));
}

#[test]
fn repeated_command_binds_to_the_most_recent_echo() {
    let command = "printf 'x\\n'";
    let content = grid_content(&format!(
        "user@host:~/repo$ {command}\r\nx\r\nuser@host:~/repo$ {command}\r\nx\r\nuser@host:~/repo$ "
    ));
    let cursor = content.grid.cursor.point.line.0;
    let (echo_start, echo_end) =
        command_echo_lines(&content, command, cursor).expect("echo should match");
    // The first run's echo is on row 0 and its output on row 1, so the
    // second run's echo must be lower than that.
    assert!(echo_start > 1, "matched the older run at row {echo_start}");
    assert_eq!(echo_end, echo_start);
    let from = block_start_line(&content, command, cursor);
    let output = clean_block_output(collect_block_lines(&content, from, cursor), command);
    assert_eq!(from, echo_end + 1);
    assert_eq!(output, "x");
}

#[test]
fn screen_scroll_delta_recovers_capped_scrollback_rotation() {
    let previous: Vec<u64> = (0..8).collect();
    // Two rows scrolled off the top and two new rows appeared at the bottom.
    let current: Vec<u64> = vec![2, 3, 4, 5, 6, 7, 8, 9];
    assert_eq!(screen_scroll_delta(&previous, &current), 2);
    // Unchanged content must not look like a scroll.
    assert_eq!(screen_scroll_delta(&previous, &previous), 0);
    // A redrawn row without scrolling also stays put.
    let mut redrawn = previous.clone();
    redrawn[7] = 99;
    assert_eq!(screen_scroll_delta(&previous, &redrawn), 0);
    // Reaching the scrollback cap can hide part of a scroll from the
    // history delta; the screen alignment recovers it.
    assert_eq!(block_scroll_delta(3, &previous, 4, &current), 2);
    assert_eq!(block_scroll_delta(3, &previous, 5, &current), 2);
}
