use super::{
    super::feather_sessions::{
        SEND_DELAY, SEND_INTERVAL, SessionTerminal,
        tests::{setup, terminal},
    },
    *,
};
use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
use project::FakeFs;
use serde_json::json;
use std::{cell::Cell, rc::Rc};
use util::path;

fn program(name: &str) -> String {
    let extension = if cfg!(windows) { ".exe" } else { "" };
    format!("{name}{extension}")
}

/// Puts agents into a folder of the search path that terminals get.
async fn install(panel: &Entity<AgentPanel>, names: &[&str], cx: &mut VisualTestContext) {
    let fs = panel.read_with(cx, |panel, _| panel.fs.clone());
    for name in names {
        let path = Path::new(path!("/tools")).join(program(name));
        fs.atomic_write(path, String::new()).await.unwrap();
    }
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.terminal.get_or_insert_default().project.env =
                    Some(HashMap::from_iter([(
                        "PATH".to_string(),
                        path!("/tools").to_string(),
                    )]));
            });
        });
    });
}

fn insert(
    panel: &Entity<AgentPanel>,
    agent: &str,
    title: &str,
    cx: &mut VisualTestContext,
) -> TerminalId {
    let terminal_id = panel
        .update_in(cx, |panel, window, cx| {
            panel.insert_test_agent_terminal(agent, title, window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    terminal_id
}

fn report(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    state: ReportedState,
    cx: &mut VisualTestContext,
) {
    panel.update_in(cx, |panel, window, cx| {
        panel.report_test_agent(terminal_id, state, window, cx);
    });
    cx.run_until_parked();
}

fn state(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    cx: &mut VisualTestContext,
) -> Option<TerminalAgentState> {
    panel.read_with(cx, |panel, _| panel.agent_state(terminal_id))
}

fn typed(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    cx: &mut VisualTestContext,
) -> String {
    let terminal = terminal(panel, terminal_id, cx);
    let input = terminal.update(cx, |terminal, _| terminal.take_input_log());
    String::from_utf8(input.concat()).unwrap()
}

fn toasts(cx: &mut VisualTestContext) -> Vec<String> {
    cx.delivered_system_notifications()
        .into_iter()
        .map(|toast| toast.body.to_string())
        .collect()
}

#[gpui::test]
async fn test_a_program_below_the_project_is_not_found(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let name = program("claude");
    fs.insert_tree(
        path!("/shop"),
        json!({ "bin": { name.clone(): "" }, "tools": { name.clone(): "" } }),
    )
    .await;
    fs.insert_tree(path!("/tools"), json!({ name.clone(): "" }))
        .await;
    fs.insert_symlink(path!("/link"), PathBuf::from(path!("/shop/tools")))
        .await;
    let extensions = program_extensions(cfg!(windows), ShellKind::Pwsh);
    let project = [PathBuf::from(path!("/shop"))];
    let find = async |folders: &[&str]| {
        let search_path = std::env::join_paths(folders).unwrap();
        find_program(fs.as_ref(), "claude", &search_path, extensions, &project).await
    };

    assert_eq!(
        find(&["bin", path!("/shop/bin"), path!("/link")]).await,
        None
    );
    assert_eq!(
        find(&[path!("/shop/bin"), path!("/link"), path!("/tools")]).await,
        Some(Path::new(path!("/tools")).join(&name))
    );
    assert_eq!(find(&[path!("/missing")]).await, None);
}

#[gpui::test]
async fn test_the_installed_agents_are_offered(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let look = |cx: &mut VisualTestContext| {
        panel.update(cx, |panel, cx| panel.look_for_terminal_agents(cx))
    };
    assert!(look(cx).await.is_empty());

    install(&panel, &["codex", "claude"], cx).await;
    let found = look(cx).await;
    let names = found
        .iter()
        .map(|agent| agent.name_in_terminal())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Claude Code in Terminal", "Codex in Terminal"]);
    panel.read_with(cx, |panel, _| assert_eq!(panel.terminal_agents(), found));
}

#[gpui::test]
async fn test_an_agent_starts_reports_through_its_file_and_continues_after_a_restart(
    cx: &mut TestAppContext,
) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    let agent = TerminalAgent::by_id("claude").unwrap();
    panel.update_in(cx, |panel, window, cx| {
        panel.new_agent_terminal(agent, None, AgentThreadSource::AgentPanel, window, cx);
    });
    cx.run_until_parked();
    let terminal_id = panel
        .read_with(cx, |panel, _| panel.active_terminal_id())
        .unwrap();
    let command = typed(&panel, terminal_id, cx);
    let shell = panel.read_with(cx, |panel, cx| panel.shell_for_agents(&None, cx).unwrap());
    assert!(
        command.starts_with(&after_clearing_the_screen(shell, "")),
        "{command}"
    );
    assert!(command.contains(&program("claude")), "{command}");
    assert!(command.contains("--settings"), "{command}");
    assert!(!command.contains("--resume"), "{command}");
    assert!(command.ends_with('\r'));

    let (fs, file_id) = panel.read_with(cx, |panel, _| {
        let session = &panel.terminal_agents.sessions[&terminal_id];
        (panel.fs.clone(), session.file_id)
    });
    assert!(fs.is_file(&settings_path(file_id)).await);
    let report = json!({ "state": "working", "conversation": "conversation-1", "time": 5 });
    fs.atomic_write(report_path(file_id), report.to_string())
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Working)
    );

    // The window closes for good, and the next start restores the terminal.
    panel.update_in(cx, |panel, window, cx| {
        panel.stop_session(SessionConversation::Terminal(terminal_id), window, cx);
    });
    cx.run_until_parked();
    assert!(!fs.is_file(&settings_path(file_id)).await);
    assert!(!fs.is_file(&report_path(file_id)).await);
    let is_shown = panel.update_in(cx, |panel, window, cx| {
        assert!(!panel.has_terminal(terminal_id));
        panel.show_session(SessionConversation::Terminal(terminal_id), window, cx)
    });
    assert!(is_shown);
    cx.run_until_parked();
    let command = typed(&panel, terminal_id, cx);
    assert!(command.contains("--resume conversation-1"), "{command}");
    assert_eq!(state(&panel, terminal_id, cx), None);
}

fn report_jobs(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    state: ReportedState,
    jobs: Vec<ScheduledJob>,
    cx: &mut VisualTestContext,
) {
    panel.update_in(cx, |panel, window, cx| {
        panel.report_test_jobs(terminal_id, state, Some(jobs), window, cx);
    });
    cx.run_until_parked();
}

fn prompts(panel: &Entity<AgentPanel>, cx: &mut VisualTestContext) -> Vec<String> {
    panel.read_with(cx, |panel, cx| {
        panel
            .agent_sessions(cx)
            .into_iter()
            .flat_map(|session| session.jobs)
            .map(|job| job.prompt)
            .collect()
    })
}

#[gpui::test]
async fn test_the_jobs_of_an_agent_are_known_until_it_ends_and_come_back_with_it(
    cx: &mut TestAppContext,
) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    let hourly = ScheduledJob {
        id: "1a2b3c4d".into(),
        schedule: "23 * * * *".into(),
        recurring: true,
        prompt: "Check the build".into(),
        runs_at: None,
        planned_at: None,
        after_limit: false,
    };
    let past = ScheduledJob {
        recurring: false,
        prompt: "Too late".into(),
        runs_at: Some(now() - chrono::TimeDelta::hours(1)),
        ..hourly.clone()
    };
    let jobs = vec![hourly, past];
    report_jobs(&panel, terminal_id, ReportedState::Done, jobs.clone(), cx);
    assert_eq!(prompts(&panel, cx), ["Check the build"]);
    // An event without the list changes nothing.
    report(&panel, terminal_id, ReportedState::Working, cx);
    assert_eq!(prompts(&panel, cx), ["Check the build"]);
    report_jobs(&panel, terminal_id, ReportedState::Done, Vec::new(), cx);
    assert!(prompts(&panel, cx).is_empty());

    report_jobs(&panel, terminal_id, ReportedState::Done, jobs, cx);
    report_jobs(&panel, terminal_id, ReportedState::Ended, Vec::new(), cx);
    assert!(prompts(&panel, cx).is_empty());

    // The conversation brings its jobs back, and says so only at the end of its next turn.
    panel.update_in(cx, |panel, window, cx| {
        let conversation = SessionConversation::Terminal(terminal_id);
        panel.stop_session(conversation, window, cx);
        assert!(panel.show_session(conversation, window, cx));
    });
    cx.run_until_parked();
    assert!(typed(&panel, terminal_id, cx).contains("--resume conversation-1"));
    report(&panel, terminal_id, ReportedState::Ready, cx);
    assert_eq!(prompts(&panel, cx), ["Check the build"]);
}

#[gpui::test]
async fn test_the_jobs_of_a_conversation_from_elsewhere_are_not_known(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let report = |agent: &str, jobs: Option<Vec<ScheduledJob>>, cx: &mut VisualTestContext| {
        let terminal_id = insert(&panel, agent, "Fix it", cx);
        panel.update_in(cx, |panel, window, cx| {
            panel.report_test_jobs(terminal_id, ReportedState::Ready, jobs, window, cx);
        });
        cx.run_until_parked();
        let may_have_jobs = panel.read_with(cx, |panel, cx| {
            let sessions = panel.agent_sessions(cx);
            let conversation = SessionConversation::Terminal(terminal_id);
            let session = sessions
                .iter()
                .find(|session| session.conversation == conversation);
            session.unwrap().may_have_jobs
        });
        may_have_jobs
    };
    assert!(!report("codex", None, cx));
    assert!(report("claude", None, cx));
    // The end of a turn says it, and the next start remembers it.
    assert!(!report("claude", Some(Vec::new()), cx));
    assert!(!report("claude", None, cx));
}

/// Asks through the keeper that the tools of this terminal get.
fn keep(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    reason: &str,
    until: DateTime<Local>,
    cx: &mut VisualTestContext,
) -> Result<()> {
    let keeper = panel.update(cx, |panel, cx| panel.session_keeper(terminal_id, cx));
    let result = cx.update(|_, cx| keeper.keep(reason.to_string(), until, cx));
    cx.run_until_parked();
    result
}

fn release(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    cx: &mut VisualTestContext,
) -> (bool, bool) {
    let keeper = panel.update(cx, |panel, cx| panel.session_keeper(terminal_id, cx));
    let released = cx.update(|_, cx| keeper.release(cx)).unwrap();
    cx.run_until_parked();
    (released.was_kept, released.is_kept_by_user)
}

/// Why the agent of this terminal keeps its session.
fn reason(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    cx: &mut VisualTestContext,
) -> Option<String> {
    panel.read_with(cx, |panel, cx| {
        let session = panel
            .agent_sessions(cx)
            .into_iter()
            .find(|session| session.conversation == SessionConversation::Terminal(terminal_id))?;
        Some(session.kept.by_agent?.reason)
    })
}

fn in_an_hour() -> DateTime<Local> {
    Local::now() + chrono::TimeDelta::hours(1)
}

#[gpui::test]
async fn test_an_agent_keeps_only_its_own_session(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    let other = insert(&panel, "claude", "Test it", cx);
    report(&panel, terminal_id, ReportedState::Working, cx);
    report(&panel, other, ReportedState::Working, cx);

    // Where a window takes its agents along, nothing is kept.
    let error = keep(&panel, terminal_id, "waits", in_an_hour(), cx).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Feather cannot keep a session without its window on this system."
    );
    assert_eq!(reason(&panel, terminal_id, cx), None);

    cx.update(|_, cx| cx.set_global(ClosedWindowsGoOn));
    keep(&panel, terminal_id, "waits", in_an_hour(), cx).unwrap();
    keep(
        &panel,
        terminal_id,
        "waits for the review",
        in_an_hour(),
        cx,
    )
    .unwrap();
    assert_eq!(
        reason(&panel, terminal_id, cx).as_deref(),
        Some("waits for the review"),
        "a new call replaces the old one"
    );
    assert_eq!(reason(&panel, other, cx), None);
    assert_eq!(release(&panel, other, cx), (false, false));
    assert!(reason(&panel, terminal_id, cx).is_some());

    // Feather would not see the end of an agent that has reported nothing.
    let silent = insert(&panel, "claude", "Silent", cx);
    assert!(keep(&panel, silent, "waits", in_an_hour(), cx).is_err());
    panel.update_in(cx, |panel, window, cx| {
        panel.close_terminal_without_activating_draft(other, window, cx);
    });
    assert!(keep(&panel, other, "waits", in_an_hour(), cx).is_err());
}

#[gpui::test]
async fn test_what_ends_the_keep_of_an_agent(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.set_global(ClosedWindowsGoOn);
        SessionStore::init_global(cx);
    });
    cx.run_until_parked();
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    let conversation = SessionConversation::Terminal(terminal_id);
    report(&panel, terminal_id, ReportedState::Working, cx);
    let keep_again = |cx: &mut VisualTestContext| {
        keep(&panel, terminal_id, "waits", in_an_hour(), cx).unwrap();
        assert!(reason(&panel, terminal_id, cx).is_some());
    };

    // The end of a turn does not end it, and the user's switch is another one.
    keep_again(cx);
    report(&panel, terminal_id, ReportedState::Done, cx);
    report(&panel, terminal_id, ReportedState::Working, cx);
    assert!(reason(&panel, terminal_id, cx).is_some());
    cx.update(|_, cx| {
        SessionStore::global(cx).update(cx, |store, cx| {
            store.update_extras(conversation, |extras| extras.keeps_running = true, cx);
        });
    });
    assert_eq!(release(&panel, terminal_id, cx), (true, true));
    assert_eq!(reason(&panel, terminal_id, cx), None);
    assert_eq!(release(&panel, terminal_id, cx), (false, true));

    // Its time is over, as after a sleep of the computer.
    keep_again(cx);
    let past = Local::now() - chrono::TimeDelta::minutes(1);
    keep(&panel, terminal_id, "waits", past, cx).unwrap();
    assert_eq!(reason(&panel, terminal_id, cx), None);
    panel.read_with(cx, |panel, _| {
        assert!(panel.terminal_agents.sessions[&terminal_id].keep.is_none());
    });

    // `/clear` tells no new id, and a report after it keeps the time of the beginning.
    let next_report = |conversation: &str, conversation_began, cx: &mut VisualTestContext| {
        panel.update_in(cx, |panel, window, cx| {
            let session = &panel.terminal_agents.sessions[&terminal_id];
            let report = AgentReport {
                state: ReportedState::Ready,
                conversation: Some(conversation.to_string()),
                time: session.report_time + 1,
                total_cost_usd: None,
                jobs: Some(Vec::new()),
                conversation_began,
                limit_resets_at: None,
            };
            panel.apply_report(terminal_id, report, window, cx);
        });
        cx.run_until_parked();
    };
    next_report("conversation-1", Some(1), cx);
    keep_again(cx);
    next_report("conversation-1", Some(1), cx);
    assert!(reason(&panel, terminal_id, cx).is_some());
    next_report("conversation-1", Some(2), cx);
    assert_eq!(reason(&panel, terminal_id, cx), None);
    // The first message only tells the id of the conversation that has begun.
    keep_again(cx);
    next_report("conversation-2", Some(2), cx);
    assert!(reason(&panel, terminal_id, cx).is_some());

    let has_keep = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, _| {
            panel.terminal_agents.sessions[&terminal_id].keep.is_some()
        })
    };
    // The agent says that it ends, or its process is gone without a word.
    keep_again(cx);
    panel.update_in(cx, |panel, window, cx| {
        let session = &panel.terminal_agents.sessions[&terminal_id];
        let report = AgentReport {
            state: ReportedState::Ended,
            conversation: session.conversation.clone(),
            time: session.report_time + 1,
            total_cost_usd: None,
            jobs: Some(Vec::new()),
            conversation_began: session.conversation_began,
            limit_resets_at: None,
        };
        panel.apply_report(terminal_id, report, window, cx);
    });
    assert!(!has_keep(cx));
    report(&panel, terminal_id, ReportedState::Working, cx);
    keep_again(cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.agent_checked(terminal_id, false, window, cx);
    });
    assert!(!has_keep(cx));

    // Another conversation, of a program that does not tell when it began.
    report(&panel, terminal_id, ReportedState::Working, cx);
    keep_again(cx);
    next_report("conversation-3", None, cx);
    assert!(!has_keep(cx));

    // A terminal that comes back does not go on with it. The switch of the user does.
    keep_again(cx);
    install(&panel, &["claude"], cx).await;
    panel.update_in(cx, |panel, window, cx| {
        panel.stop_session(conversation, window, cx);
        assert!(panel.show_session(conversation, window, cx));
    });
    cx.run_until_parked();
    report(&panel, terminal_id, ReportedState::Ready, cx);
    assert_eq!(release(&panel, terminal_id, cx), (false, true));
}

fn set_kept_by_user(session: SessionConversation, is_kept: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        SessionStore::global(cx).update(cx, |store, cx| {
            store.update_extras(session, |extras| extras.keeps_running = is_kept, cx);
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn test_the_keep_of_an_agent_ends_with_its_tools(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.set_global(ClosedWindowsGoOn);
        SessionStore::init_global(cx);
    });
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    report(&panel, terminal_id, ReportedState::Working, cx);
    set_kept_by_user(SessionConversation::Terminal(terminal_id), true, cx);
    keep(&panel, terminal_id, "waits", in_an_hour(), cx).unwrap();
    let set_tools = |are_on: bool, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.agent.get_or_insert_default().terminal_code_tools = Some(are_on);
                });
            });
        });
        cx.run_until_parked();
    };
    set_tools(true, cx);
    assert!(reason(&panel, terminal_id, cx).is_some());
    set_tools(false, cx);
    assert_eq!(reason(&panel, terminal_id, cx), None);
    set_tools(true, cx);
    assert_eq!(release(&panel, terminal_id, cx), (false, true));
}

#[gpui::test]
async fn test_a_silent_agent_counts_while_the_user_keeps_it_and_it_runs(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.set_global(ClosedWindowsGoOn);
        SessionStore::init_global(cx);
    });
    let terminal_id = insert(&panel, "codex", "Fix it", cx);
    let conversation = SessionConversation::Terminal(terminal_id);
    // Its place among the sessions, and among the terminals that end with the window.
    let counts = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| {
            let sessions = panel.agent_sessions(cx);
            assert!(
                sessions
                    .iter()
                    .all(|session| { session.work == ThreadWork::Idle && session.kept.by_user })
            );
            (sessions.len(), panel.terminals_without_reports(cx).len())
        })
    };
    let look = |is_running: bool, cx: &mut VisualTestContext| {
        panel.update_in(cx, |panel, window, cx| {
            panel.agent_checked(terminal_id, is_running, window, cx);
        });
        cx.run_until_parked();
    };
    assert_eq!(counts(cx), (0, 1), "without the switch nothing changes");
    set_kept_by_user(conversation, true, cx);
    assert_eq!(counts(cx), (1, 0));

    // One look is too early on a slow computer. After it ran, one look is enough.
    look(false, cx);
    assert_eq!(counts(cx), (1, 0));
    look(true, cx);
    assert_eq!(counts(cx), (1, 0));
    look(false, cx);
    assert_eq!(counts(cx), (0, 1));
    look(true, cx);
    assert_eq!(counts(cx), (0, 1), "another program runs there");

    // An agent that never came up, and one that said that it ends.
    let missing = insert(&panel, "codex", "Fix it", cx);
    set_kept_by_user(SessionConversation::Terminal(missing), true, cx);
    assert_eq!(counts(cx), (1, 1));
    for _ in 0..2 {
        panel.update_in(cx, |panel, window, cx| {
            panel.agent_checked(missing, false, window, cx);
        });
    }
    assert_eq!(counts(cx), (0, 2));
    let ended = insert(&panel, "claude", "Fix it", cx);
    set_kept_by_user(SessionConversation::Terminal(ended), true, cx);
    report(&panel, ended, ReportedState::Ready, cx);
    assert_eq!(counts(cx), (1, 2));
    report(&panel, ended, ReportedState::Ended, cx);
    assert_eq!(counts(cx), (0, 3));
}

#[gpui::test]
async fn test_an_agent_that_did_not_start_is_not_kept(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.set_global(ClosedWindowsGoOn);
        SessionStore::init_global(cx);
    });
    let start = |cx: &mut VisualTestContext| {
        let agent = TerminalAgent::by_id("codex").unwrap();
        panel.update_in(cx, |panel, window, cx| {
            panel.new_agent_terminal(agent, None, AgentThreadSource::AgentPanel, window, cx);
        });
        cx.run_until_parked();
        let terminal_id = panel.read_with(cx, |panel, _| panel.active_terminal_id());
        set_kept_by_user(
            SessionConversation::Terminal(terminal_id.unwrap()),
            true,
            cx,
        );
        panel.read_with(cx, |panel, cx| panel.agent_sessions(cx).len())
    };
    // It is not installed, and its terminal opens without it.
    assert_eq!(start(cx), 0);
    install(&panel, &["codex"], cx).await;
    assert_eq!(start(cx), 1);
}

#[gpui::test]
async fn test_the_switch_starts_the_ended_process_of_a_chat_again(cx: &mut TestAppContext) {
    // Before the panel, which follows the switch from its start on.
    cx.update(|cx| {
        cx.set_global(ClosedWindowsGoOn);
        crate::feather_session_store::init(cx);
    });
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let agent = agent_servers::FakeIdleAgent::new(true, true);
    crate::test_support::open_thread_with_server(&panel, Rc::new(agent.clone()), cx);
    crate::test_support::send_message(&panel, cx);
    let session = panel.read_with(cx, |panel, cx| {
        SessionConversation::Thread(panel.active_thread_id(cx).unwrap())
    });
    let is_kept = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| {
            let sessions = panel.loaded_sessions(cx);
            sessions
                .iter()
                .any(|loaded| loaded.conversation == session && loaded.kept.by_user)
        })
    };
    let wait = |cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_secs(11 * 60));
        cx.run_until_parked();
    };
    wait(cx);
    assert_eq!((agent.started(), agent.ended()), (1, 1));

    // Nothing can reach an agent that does not start again.
    agent.fail_starts(Some("the program is missing"));
    set_kept_by_user(session, true, cx);
    assert!(!is_kept(cx));
    set_kept_by_user(session, false, cx);
    agent.fail_starts(None);
    set_kept_by_user(session, true, cx);
    assert!(is_kept(cx));
    assert_eq!(agent.started(), 2);

    wait(cx);
    wait(cx);
    assert_eq!(agent.ended(), 1, "it stays while the user keeps the chat");
    set_kept_by_user(session, false, cx);
    wait(cx);
    assert_eq!(agent.ended(), 2);
}

#[gpui::test]
async fn test_only_sessions_that_can_go_on_have_the_switch_of_the_user(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let sessions = ["claude", "codex", "gemini"]
        .map(|agent| SessionConversation::Terminal(insert(&panel, agent, "Fix it", cx)));
    let chat = SessionConversation::Thread(ThreadId::new());
    let have_it = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| {
            [sessions[0], sessions[1], sessions[2], chat]
                .map(|session| panel.has_keep_entry(session, cx))
        })
    };
    assert_eq!(have_it(cx), [false; 4]);
    cx.update(|_, cx| cx.set_global(ClosedWindowsGoOn));
    // Gemini does not tell what it does.
    assert_eq!(have_it(cx), [true, true, false, true]);
}

/// The file that each running Claude Code has. The process of the test stands for it.
async fn say_running(
    panel: &Entity<AgentPanel>,
    file: Option<serde_json::Value>,
    cx: &mut VisualTestContext,
) {
    let fs = panel.read_with(cx, |panel, _| panel.fs.clone());
    let process_id = std::process::id();
    let path = Path::new(path!("/claude/sessions")).join(format!("{process_id}.json"));
    match file {
        Some(mut file) => {
            file["pid"] = json!(process_id);
            file["sessionId"] = json!("conversation-1");
            file["startedAt"] = json!(chrono::Utc::now().timestamp_millis());
            fs.atomic_write(path, file.to_string()).await.unwrap();
        }
        None => fs
            .remove_file(&path, RemoveOptions::default())
            .await
            .unwrap(),
    }
}

/// Ends the terminal of a session, opens the session again, and returns what was typed there.
fn open_again(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    cx: &mut VisualTestContext,
) -> String {
    panel.update_in(cx, |panel, window, cx| {
        let conversation = SessionConversation::Terminal(terminal_id);
        panel.stop_session(conversation, window, cx);
        assert!(panel.show_session(conversation, window, cx));
    });
    cx.run_until_parked();
    typed(panel, terminal_id, cx)
}

#[gpui::test]
async fn test_a_session_in_the_background_is_joined_and_every_other_one_resumed(
    cx: &mut TestAppContext,
) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    cx.update(|_, cx| cx.set_global(ClaudeFolder(PathBuf::from(path!("/claude")))));
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    report(&panel, terminal_id, ReportedState::Done, cx);

    let in_background = json!({ "kind": "bg", "jobId": "671f77ee", "status": "busy" });
    say_running(&panel, Some(in_background), cx).await;
    let command = open_again(&panel, terminal_id, cx);
    assert!(command.contains(" attach 671f77ee"), "{command}");
    for option in ["--resume", "--settings", "--mcp-config"] {
        assert!(!command.contains(option), "{command}");
    }

    let in_terminal = json!({ "kind": "interactive", "status": "busy" });
    say_running(&panel, Some(in_terminal), cx).await;
    let command = open_again(&panel, terminal_id, cx);
    assert!(command.contains("--resume conversation-1"), "{command}");

    say_running(&panel, None, cx).await;
    let command = open_again(&panel, terminal_id, cx);
    assert!(command.contains("--resume conversation-1"), "{command}");
}

#[gpui::test]
async fn test_a_session_in_the_background_is_left_without_a_question(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    cx.update(|_, cx| {
        cx.set_global(ClaudeFolder(PathBuf::from(path!("/claude"))));
        cx.set_global(ClosedWindowsGoOn);
    });
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    report(&panel, terminal_id, ReportedState::Done, cx);
    let in_background = json!({ "kind": "bg", "jobId": "671f77ee", "status": "busy" });
    say_running(&panel, Some(in_background), cx).await;
    open_again(&panel, terminal_id, cx);

    let conversation = SessionConversation::Terminal(terminal_id);
    panel.read_with(cx, |panel, cx| {
        assert!(panel.has_terminal(terminal_id));
        // The question before a window closes names these terminals and sessions.
        assert!(panel.terminals_without_reports(cx).is_empty());
        let is_loaded = panel
            .loaded_sessions(cx)
            .iter()
            .any(|session| session.conversation == conversation);
        assert!(!is_loaded);
        assert!(!panel.has_keep_entry(conversation, cx));
        assert_eq!(panel.takes_text(terminal_id), None);
    });
    let work = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, _| panel.work_of_joined_session(terminal_id))
    };
    assert_eq!(work(cx), Some(ThreadWork::Working));
    let waiting = json!({ "kind": "bg", "jobId": "671f77ee", "status": "waiting" });
    say_running(&panel, Some(waiting), cx).await;
    cx.executor().advance_clock(JOB_CHECK_INTERVAL * 2);
    cx.run_until_parked();
    assert_eq!(work(cx), Some(ThreadWork::WaitingForAnswer));

    panel.update_in(cx, |panel, window, cx| panel.end_terminals(&[], window, cx));
    panel.read_with(cx, |panel, _| assert!(!panel.has_terminal(terminal_id)));
}

#[gpui::test]
async fn test_a_session_that_ended_in_the_background_is_resumed_in_place_of_its_shell(
    cx: &mut TestAppContext,
) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    cx.update(|_, cx| cx.set_global(ClaudeFolder(PathBuf::from(path!("/claude")))));
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    report(&panel, terminal_id, ReportedState::Done, cx);
    let in_background = json!({ "kind": "bg", "jobId": "671f77ee", "status": "busy" });
    say_running(&panel, Some(in_background), cx).await;
    open_again(&panel, terminal_id, cx);
    let conversation = SessionConversation::Terminal(terminal_id);
    let leave = async |cx: &mut VisualTestContext| {
        let leaving = panel.update_in(cx, |panel, window, cx| {
            panel.leave_ended_session(conversation, window, cx)
        });
        leaving.await;
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| panel.has_terminal(terminal_id))
    };
    // It still runs.
    assert!(leave(cx).await);

    say_running(&panel, None, cx).await;
    cx.executor().advance_clock(JOB_CHECK_INTERVAL * 2);
    cx.run_until_parked();
    panel.read_with(cx, |panel, _| {
        assert!(panel.joined_session_has_ended(conversation));
        assert_eq!(
            panel.work_of_joined_session(terminal_id),
            Some(ThreadWork::Idle)
        );
    });
    assert!(!leave(cx).await);
    let is_shown = panel.update_in(cx, |panel, window, cx| {
        panel.show_session(conversation, window, cx)
    });
    assert!(is_shown);
    cx.run_until_parked();
    let command = typed(&panel, terminal_id, cx);
    assert!(command.contains("--resume conversation-1"), "{command}");
    panel.read_with(cx, |panel, _| {
        assert!(!panel.joined_session_has_ended(conversation));
    });
}

/// Starts Claude Code in a terminal, and returns what was typed there.
fn start_claude(panel: &Entity<AgentPanel>, cx: &mut VisualTestContext) -> (TerminalId, String) {
    let agent = TerminalAgent::by_id("claude").unwrap();
    panel.update_in(cx, |panel, window, cx| {
        panel.new_agent_terminal(agent, None, AgentThreadSource::AgentPanel, window, cx);
    });
    cx.run_until_parked();
    let terminal_id = panel
        .read_with(cx, |panel, _| panel.active_terminal_id())
        .unwrap();
    let command = typed(panel, terminal_id, cx);
    (terminal_id, command)
}

/// The rules in the settings that Claude Code starts with.
async fn permissions(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    cx: &mut VisualTestContext,
) -> serde_json::Value {
    let (fs, file_id) = panel.read_with(cx, |panel, _| {
        let session = &panel.terminal_agents.sessions[&terminal_id];
        (panel.fs.clone(), session.file_id)
    });
    let settings = fs.load(&settings_path(file_id)).await.unwrap();
    let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
    settings["permissions"]["allow"].clone()
}

#[gpui::test]
async fn test_claude_code_starts_with_the_tools_of_feather_until_its_terminal_closes(
    cx: &mut TestAppContext,
) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| ::feather_agent_tools::init(cx));
    install(&panel, &["claude"], cx).await;
    let (terminal_id, command) = start_claude(&panel, cx);
    let config_path = panel.read_with(cx, |panel, _| {
        let session = &panel.terminal_agents.sessions[&terminal_id];
        let code_tools = session._code_tools.as_ref();
        code_tools.unwrap().config_path().to_path_buf()
    });
    assert!(config_path.is_file());
    let name = config_path.file_name().unwrap().to_str().unwrap();
    let positions = ["--mcp-config", name, "--settings"].map(|word| command.find(word).unwrap());
    assert!(positions.is_sorted(), "{command}");
    let rules = permissions(&panel, terminal_id, cx).await;
    assert_eq!(rules, json!(rules_for_tools()));
    assert_eq!(rules[0], "mcp__feather__get_file_problems");
    assert!(!rules.to_string().contains("reformat_file"));

    panel.update_in(cx, |panel, window, cx| {
        panel.close_terminal_without_activating_draft(terminal_id, window, cx);
    });
    cx.run_until_parked();
    assert!(!config_path.exists(), "the access ends with the terminal");
}

#[gpui::test]
async fn test_claude_code_starts_without_the_tools_when_they_are_off_or_fail(
    cx: &mut TestAppContext,
) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    // Nobody has started the server of the tools, so the registration fails.
    let failed = start_claude(&panel, cx);

    cx.update(|_, cx| {
        ::feather_agent_tools::init(cx);
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.agent.get_or_insert_default().terminal_code_tools = Some(false);
            });
        });
    });
    let turned_off = start_claude(&panel, cx);
    for (terminal_id, command) in [failed, turned_off] {
        assert!(command.contains("--settings"), "{command}");
        assert!(!command.contains("--mcp-config"), "{command}");
        assert!(permissions(&panel, terminal_id, cx).await.is_null());
    }
}

/// Starts Claude Code, writes these lines as the file of its session, and continues the session in a
/// terminal where the jobs of its conversation are not remembered.
async fn continue_with_file(
    panel: &Entity<AgentPanel>,
    lines: &[serde_json::Value],
    cx: &mut VisualTestContext,
) -> (TerminalId, String) {
    install(panel, &["claude"], cx).await;
    cx.update(|_, cx| cx.set_global(ClaudeFolder(PathBuf::from(path!("/claude")))));
    let agent = TerminalAgent::by_id("claude").unwrap();
    panel.update_in(cx, |panel, window, cx| {
        panel.new_agent_terminal(agent, None, AgentThreadSource::AgentPanel, window, cx);
    });
    cx.run_until_parked();
    let terminal_id = panel
        .read_with(cx, |panel, _| panel.active_terminal_id())
        .unwrap();
    let is_there = |conversation: Option<String>, cx: &mut VisualTestContext| {
        panel.update_in(cx, |panel, window, cx| {
            let report = AgentReport {
                state: ReportedState::Ready,
                conversation,
                time: 1,
                total_cost_usd: None,
                jobs: None,
                conversation_began: None,
                limit_resets_at: None,
            };
            panel.apply_report(terminal_id, report, window, cx);
        });
        cx.run_until_parked();
    };
    // Claude Code tells the id of its session when it starts.
    let conversation = Uuid::new_v4().to_string();
    is_there(Some(conversation.clone()), cx);
    let fs = panel.read_with(cx, |panel, _| panel.fs.clone());
    let content = lines.iter().map(|line| format!("{line}\n")).collect();
    let file =
        Path::new(path!("/claude/projects/-elsewhere")).join(format!("{conversation}.jsonl"));
    fs.atomic_write(file, content).await.unwrap();

    panel.update_in(cx, |panel, window, cx| {
        let conversation = SessionConversation::Terminal(terminal_id);
        panel.stop_session(conversation, window, cx);
        assert!(panel.show_session(conversation, window, cx));
    });
    cx.run_until_parked();
    // The agent says that it is there, which does not tell its jobs.
    is_there(Some(conversation.clone()), cx);
    (terminal_id, conversation)
}

/// Whether the only session with a report may have jobs, and the prompts of those that it has.
fn known_jobs(panel: &Entity<AgentPanel>, cx: &mut VisualTestContext) -> (bool, Vec<String>) {
    let may_have_jobs = panel.read_with(cx, |panel, cx| {
        let sessions = panel.agent_sessions(cx);
        assert_eq!(sessions.len(), 1);
        sessions[0].may_have_jobs
    });
    (may_have_jobs, prompts(panel, cx))
}

#[gpui::test]
async fn test_a_continued_session_whose_file_names_no_job_has_none(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let line = json!({ "type": "user", "message": { "role": "user", "content": "Fix it" } });
    let (_, conversation) = continue_with_file(&panel, &[line], cx).await;
    assert_eq!(known_jobs(&panel, cx), (false, Vec::new()));
    // The next start knows it without the file.
    let remembered = cx.update(|_, cx| remembered_jobs(&conversation, cx));
    assert_eq!(remembered, Some(Vec::new()));
}

#[gpui::test]
async fn test_a_continued_session_has_the_job_that_its_file_names(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let planned = json!({
        "type": "assistant",
        "timestamp": Utc::now().to_rfc3339(),
        "message": { "content": [{
            "type": "tool_use",
            "id": "toolu_1",
            "name": "CronCreate",
            "input": { "cron": "23 * * * *", "prompt": "Check the build" },
        }] },
    });
    let answered = json!({
        "type": "user",
        "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_1" }] },
        "toolUseResult": { "id": "1a2b3c4d" },
    });
    let (terminal_id, conversation) = continue_with_file(&panel, &[planned, answered], cx).await;
    let expected = (false, vec!["Check the build".to_string()]);
    assert_eq!(known_jobs(&panel, cx), expected);
    let remembered = cx.update(|_, cx| remembered_jobs(&conversation, cx));
    assert_eq!(remembered.map(|jobs| jobs.len()), Some(1));

    // A report of the conversation that the program goes on with reads its file too.
    panel.update_in(cx, |panel, window, cx| {
        let report = |conversation: &str, time| AgentReport {
            state: ReportedState::Ready,
            conversation: Some(conversation.to_string()),
            time,
            total_cost_usd: None,
            jobs: None,
            conversation_began: None,
            limit_resets_at: None,
        };
        let other = "0b7f1c5e-3a52-4d0e-9d0a-2f6f1f8f6a11";
        panel.apply_report(terminal_id, report(other, 2), window, cx);
        assert!(panel.terminal_agents.sessions[&terminal_id].may_have_jobs);
    });
    cx.run_until_parked();
    // It has no file, so its jobs stay unknown.
    assert_eq!(known_jobs(&panel, cx), (true, Vec::new()));
}

fn pause(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    hours: i64,
    cx: &mut VisualTestContext,
) {
    panel.update_in(cx, |panel, window, cx| {
        let resets_at = now() + chrono::TimeDelta::hours(hours);
        panel.report_test_pause(terminal_id, resets_at, window, cx);
    });
    cx.run_until_parked();
}

fn is_paused(
    panel: &Entity<AgentPanel>,
    terminal_id: TerminalId,
    cx: &mut VisualTestContext,
) -> bool {
    panel.read_with(cx, |panel, _| panel.pause_of_agent(terminal_id).is_some())
}

#[gpui::test]
async fn test_an_agent_is_paused_until_it_says_something_else(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    for state in [
        ReportedState::Working,
        ReportedState::Waiting,
        ReportedState::Failed,
        ReportedState::Ready,
        ReportedState::Ended,
    ] {
        report(&panel, terminal_id, ReportedState::Working, cx);
        pause(&panel, terminal_id, 2, cx);
        assert!(is_paused(&panel, terminal_id, cx));
        assert_eq!(
            prompts(&panel, cx),
            ["Goes on when the usage limit resets"],
            "before {state:?}"
        );
        report(&panel, terminal_id, state, cx);
        assert!(!is_paused(&panel, terminal_id, cx), "{state:?}");
        assert!(prompts(&panel, cx).is_empty(), "{state:?}");
    }
}

#[gpui::test]
async fn test_a_pause_passes_without_a_sign_of_the_agent(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    pause(&panel, terminal_id, 2, cx);
    let changes = Rc::new(Cell::new(0));
    cx.update(|_, cx| {
        let changes = changes.clone();
        cx.subscribe(&panel, move |_, event: &AgentPanelEvent, _| {
            if matches!(event, AgentPanelEvent::EntryChanged) {
                changes.set(changes.get() + 1);
            }
        })
        .detach();
    });
    cx.executor().advance_clock(PAUSE_CHECK_INTERVAL);
    cx.run_until_parked();
    assert_eq!(changes.get(), 0);
    // The clock of the computer goes on, which a test cannot turn.
    panel.update(cx, |panel, _| {
        let session = panel.terminal_agents.sessions.get_mut(&terminal_id);
        let limit = session.unwrap().limit.as_mut().unwrap();
        limit.resets_at = now() - chrono::TimeDelta::minutes(16);
    });
    cx.executor().advance_clock(PAUSE_CHECK_INTERVAL);
    cx.run_until_parked();
    assert_eq!(changes.get(), 1);
    assert!(!is_paused(&panel, terminal_id, cx));
    cx.executor().advance_clock(PAUSE_CHECK_INTERVAL);
    cx.run_until_parked();
    assert_eq!(changes.get(), 1);
}

#[gpui::test]
async fn test_a_pause_ends_when_the_user_cancels_the_wait(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    let terminal = terminal(&panel, terminal_id, cx);
    let write = |output: &str, cx: &mut VisualTestContext| {
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(output.as_bytes(), cx);
        });
        panel.update_in(cx, |panel, window, cx| {
            panel.agent_checked(terminal_id, true, window, cx);
        });
        cx.run_until_parked();
    };
    let waits = "Continuing automatically at 3:45pm\r\n";
    // The wait for an earlier limit was cancelled in the same terminal.
    write("Automatic continue cancelled\r\n", cx);
    pause(&panel, terminal_id, 2, cx);
    write("The list is closed\r\n", cx);
    assert!(is_paused(&panel, terminal_id, cx));

    write(waits, cx);
    assert!(is_paused(&panel, terminal_id, cx));
    write(
        &format!(
            "Automatic continue cancelled\r\n{}",
            "hint\r\n".repeat(BOTTOM_LINES)
        ),
        cx,
    );
    assert!(!is_paused(&panel, terminal_id, cx));
    // The user chooses in `/rate-limit-options` to wait all the same.
    write(waits, cx);
    assert!(is_paused(&panel, terminal_id, cx));
}

#[gpui::test]
async fn test_a_turn_that_the_limit_cut_can_have_planned_a_job(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let (terminal_id, conversation) = continue_with_file(&panel, &[], cx).await;
    assert_eq!(known_jobs(&panel, cx), (false, Vec::new()));
    let prompt = "The usage limit was reset. Go on.";
    let planned = json!({
        "type": "assistant",
        "timestamp": Utc::now().to_rfc3339(),
        "message": { "content": [{
            "type": "tool_use",
            "id": "toolu_1",
            "name": "CronCreate",
            "input": { "cron": "23 * * * *", "prompt": prompt, "recurring": false },
        }] },
    });
    let answered = json!({
        "type": "user",
        "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_1" }] },
        "toolUseResult": { "id": "1a2b3c4d" },
    });
    let fs = panel.read_with(cx, |panel, _| panel.fs.clone());
    let file =
        Path::new(path!("/claude/projects/-elsewhere")).join(format!("{conversation}.jsonl"));
    let content = format!("{planned}\n{answered}\n");
    fs.atomic_write(file, content).await.unwrap();

    let mut time = 10;
    let mut say = |state, limit_resets_at, cx: &mut VisualTestContext| {
        time += 1;
        panel.update_in(cx, |panel, window, cx| {
            let report = AgentReport {
                state,
                conversation: Some(conversation.clone()),
                time,
                total_cost_usd: None,
                jobs: None,
                conversation_began: None,
                limit_resets_at,
            };
            panel.apply_report(terminal_id, report, window, cx);
        });
        cx.run_until_parked();
    };
    let resets_at = now() + chrono::TimeDelta::minutes(30);
    say(ReportedState::Paused, Some(resets_at), cx);
    assert_eq!(
        prompts(&panel, cx),
        ["Goes on when the usage limit resets", prompt]
    );
    // Claude Code does not wait itself, and goes on with its job all the same.
    say(ReportedState::Ready, None, cx);
    assert_eq!(prompts(&panel, cx), [prompt]);
    assert!(is_paused(&panel, terminal_id, cx));
}

#[gpui::test]
async fn test_a_remembered_job_ends_with_its_age(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let job = |days: i64| ScheduledJob {
        id: format!("planned-{days}"),
        schedule: "23 * * * *".into(),
        recurring: true,
        prompt: format!("Planned {days} days ago"),
        runs_at: None,
        planned_at: Some(now() - chrono::TimeDelta::days(days)),
        after_limit: false,
    };
    cx.update(|_, cx| remember_jobs("conversation-1", &[job(40), job(20)], cx));
    cx.run_until_parked();
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.report_test_jobs(terminal_id, ReportedState::Ready, None, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(prompts(&panel, cx), ["Planned 20 days ago"]);
}

#[gpui::test]
async fn test_the_jobs_of_a_chat_are_remembered(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let connection = acp_thread::StubAgentConnection::new();
    let planned = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "create",
        "title": "CronCreate",
        "status": "completed",
        "rawInput": { "cron": "23 * * * *", "prompt": "Check the build" },
        "_meta": { "claudeCode": {
            "toolName": "CronCreate",
            "toolResponse": { "id": "1a2b3c4d", "recurring": true },
        } },
    });
    connection.set_next_prompt_updates(vec![serde_json::from_value(planned).unwrap()]);
    crate::test_support::open_thread_with_connection(&panel, connection, cx);
    crate::test_support::send_message(&panel, cx);
    let session_id = crate::test_support::active_session_id(&panel, cx);
    let jobs = cx
        .update(|_, cx| remembered_jobs(&session_id.0, cx))
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].prompt, "Check the build");
    assert!(jobs[0].planned_at.is_some());
}

#[gpui::test]
async fn test_a_session_has_the_name_of_its_agent_until_the_agent_sets_a_title(
    cx: &mut TestAppContext,
) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    let agent = TerminalAgent::by_id("claude").unwrap();
    panel.update_in(cx, |panel, window, cx| {
        panel.new_agent_terminal(agent, None, AgentThreadSource::AgentPanel, window, cx);
    });
    cx.run_until_parked();
    let terminal_id = panel
        .read_with(cx, |panel, _| panel.active_terminal_id())
        .unwrap();
    let terminal = terminal(&panel, terminal_id, cx);
    // In the tab and in the notifications, and in the list and its search.
    let titles = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| {
            let store = TerminalThreadMetadataStore::global(cx).read(cx);
            let listed = store.entry(terminal_id).unwrap().editable_title();
            let shown = panel.terminals[&terminal_id].title(cx);
            (shown.to_string(), listed.to_string())
        })
    };
    let set_title = |title: &str, cx: &mut VisualTestContext| {
        terminal.update(cx, |terminal, cx| {
            terminal.breadcrumb_text = title.to_string();
            cx.emit(TerminalEvent::BreadcrumbsChanged);
        });
        cx.run_until_parked();
    };
    let named = |title: &str| (title.to_string(), title.to_string());

    assert_eq!(titles(cx), named("Claude Code"));
    set_title(r"C:\WINDOWS\system32\cmd.exe - claude.cmd", cx);
    assert_eq!(titles(cx), named("Claude Code"));
    // The spinner of the agent is no part of the name, in the tab, the list or anywhere else.
    set_title("✳ Fix the login", cx);
    assert_eq!(titles(cx), named("Fix the login"));
    set_title("powershell.exe", cx);
    assert_eq!(titles(cx).1, "Fix the login");

    let view = panel.read_with(cx, |panel, _| panel.terminals[&terminal_id].view.clone());
    view.update(cx, |view, cx| {
        view.set_custom_title(Some("Login".to_string()), cx);
    });
    cx.run_until_parked();
    set_title("⠋ Another task", cx);
    assert_eq!(titles(cx), named("Login"));

    // What an earlier run saved from the shell.
    let mut saved = panel
        .read_with(cx, |panel, cx| panel.terminal_metadata(terminal_id, cx))
        .unwrap();
    saved.title = "shop — powershell.exe".into();
    saved.custom_title = None;
    assert_eq!(saved.display_title().as_ref(), "Claude Code");
    assert_eq!(saved.editable_title().as_ref(), "Claude Code");
}

#[gpui::test]
async fn test_a_terminal_opens_when_its_agent_is_gone(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    report(&panel, terminal_id, ReportedState::Done, cx);
    panel.update_in(cx, |panel, window, cx| {
        let conversation = SessionConversation::Terminal(terminal_id);
        panel.stop_session(conversation, window, cx);
        assert!(panel.show_session(conversation, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(typed(&panel, terminal_id, cx), "");
    // The conversation is still known when the agent is installed again.
    let saved = panel.read_with(cx, |panel, cx| panel.terminal_metadata(terminal_id, cx));
    assert_eq!(
        saved.unwrap().agent,
        Some(AgentInTerminal {
            id: "claude".into(),
            conversation: Some("conversation-1".into()),
        })
    );
}

#[gpui::test]
async fn test_the_state_is_shown_with_one_toast_for_each_event(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let hidden = insert(&panel, "claude", "Hidden", cx);
    insert(&panel, "claude", "Shown", cx);
    let terminal = terminal(&panel, hidden, cx);

    // Without a report the bell is all there is.
    terminal.update(cx, |_, cx| cx.emit(TerminalEvent::Bell));
    cx.run_until_parked();
    assert_eq!(toasts(cx).len(), 1);

    report(&panel, hidden, ReportedState::Ready, cx);
    report(&panel, hidden, ReportedState::Working, cx);
    assert!(toasts(cx).is_empty());
    let shown_before = cx.shown_system_notifications().len();

    report(&panel, hidden, ReportedState::Waiting, cx);
    terminal.update(cx, |_, cx| {
        cx.emit(TerminalEvent::Bell);
        cx.emit(TerminalEvent::Notification("Permission needed".into()));
    });
    report(&panel, hidden, ReportedState::Waiting, cx);
    assert_eq!(cx.shown_system_notifications().len(), shown_before + 1);
    let toast = toasts(cx).pop().unwrap();
    assert!(
        toast.starts_with("Claude Code · Waiting for your answer"),
        "{toast}"
    );
    panel.read_with(cx, |panel, cx| {
        let terminals = panel.terminals(cx);
        let info = terminals.iter().find(|info| info.id == hidden).unwrap();
        assert_eq!(info.agent_state, Some(TerminalAgentState::Waiting));
        assert!(info.has_notification);
    });

    // Each answer is news, also while background agents of the session still work.
    for _ in 0..2 {
        report(&panel, hidden, ReportedState::Working, cx);
        assert!(toasts(cx).is_empty());
        report(&panel, hidden, ReportedState::Answered, cx);
        assert!(toasts(cx).pop().unwrap().contains("Answered"));
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.agent_state(hidden), Some(TerminalAgentState::Working));
        });
    }

    report(&panel, hidden, ReportedState::Working, cx);
    assert!(toasts(cx).is_empty());
    report(&panel, hidden, ReportedState::Done, cx);
    assert!(toasts(cx).pop().unwrap().contains("Finished"));
}

#[gpui::test]
async fn test_the_time_of_the_last_activity_is_kept(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| SessionStore::init_global(cx));
    cx.run_until_parked();
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    let active_at = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let store = SessionStore::global(cx).read(cx);
            store
                .extras(SessionConversation::Terminal(terminal_id))
                .active_at
        })
    };

    // That an agent is there says nothing about what it did.
    report(&panel, terminal_id, ReportedState::Ready, cx);
    assert_eq!(active_at(cx), None);
    report(&panel, terminal_id, ReportedState::Working, cx);
    let began = active_at(cx).unwrap();
    report(&panel, terminal_id, ReportedState::Done, cx);
    assert!(active_at(cx).unwrap() >= began);
}

#[gpui::test]
async fn test_an_answer_and_an_interruption_change_the_state(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let terminal_id = insert(&panel, "codex", "Fix it", cx);
    let terminal = terminal(&panel, terminal_id, cx);
    let press = |key: &'static [u8], cx: &mut VisualTestContext| {
        terminal.update(cx, |terminal, cx| {
            terminal.input(key);
            cx.emit(TerminalEvent::Wakeup);
        });
        cx.run_until_parked();
    };

    report(&panel, terminal_id, ReportedState::Waiting, cx);
    press(b"\x1b[B", cx);
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Waiting)
    );
    press(b"\r", cx);
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Working)
    );

    // Output goes on, so the key did not stop the agent.
    press(b"\x1b", cx);
    for _ in 0..4 {
        cx.executor().advance_clock(CHECK_DELAY / 4);
        terminal.update(cx, |_, cx| cx.emit(TerminalEvent::Wakeup));
        cx.run_until_parked();
    }
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Working)
    );
    cx.executor().advance_clock(CHECK_DELAY);
    cx.run_until_parked();
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Ready)
    );
}

#[gpui::test]
async fn test_a_key_at_the_prompt_leaves_background_agents_at_work(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let terminal_id = insert(&panel, "claude", "Fix it", cx);
    let terminal = terminal(&panel, terminal_id, cx);
    let press_escape = |cx: &mut VisualTestContext| {
        terminal.update(cx, |terminal, cx| {
            terminal.input(b"\x1b".as_slice());
            cx.emit(TerminalEvent::Wakeup);
        });
        cx.run_until_parked();
        cx.executor().advance_clock(CHECK_DELAY * 2);
        cx.run_until_parked();
    };

    report(&panel, terminal_id, ReportedState::Answered, cx);
    press_escape(cx);
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Working)
    );
    // As when the user denies what a background agent asks.
    report(&panel, terminal_id, ReportedState::Waiting, cx);
    press_escape(cx);
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Working)
    );

    // A turn that the user starts can be stopped as before.
    report(&panel, terminal_id, ReportedState::Working, cx);
    press_escape(cx);
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Ready)
    );
}

#[gpui::test]
async fn test_an_agent_that_is_gone_does_not_work(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let terminal_id = insert(&panel, "claude", "Crashed", cx);
    insert(&panel, "claude", "Shown", cx);
    report(&panel, terminal_id, ReportedState::Working, cx);
    let check = |is_running: bool, cx: &mut VisualTestContext| {
        panel.update_in(cx, |panel, window, cx| {
            panel.agent_checked(terminal_id, is_running, window, cx);
        });
        cx.run_until_parked();
    };
    check(true, cx);
    assert_eq!(
        state(&panel, terminal_id, cx),
        Some(TerminalAgentState::Working)
    );
    check(false, cx);
    assert_eq!(state(&panel, terminal_id, cx), None);
    assert!(
        toasts(cx)
            .pop()
            .unwrap()
            .contains("ended before it was done")
    );
}

#[gpui::test]
async fn test_the_task_waits_until_the_agent_says_it_is_ready(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude", "codex"], cx).await;
    let start = |agent: &str, cx: &mut VisualTestContext| {
        let agent = TerminalAgent::by_id(agent);
        let conversation = panel
            .update_in(cx, |panel, window, cx| {
                panel.start_session_terminal(
                    SessionTerminal {
                        agent,
                        options: Default::default(),
                        title: "Fix it".into(),
                        task: "Fix the bug".into(),
                        sends_task: false,
                        working_directory: PathBuf::from("/project"),
                        focus: true,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        cx.run_until_parked();
        let SessionConversation::Terminal(terminal_id) = conversation else {
            panic!("expected a terminal");
        };
        typed(&panel, terminal_id, cx);
        // The agent asks about the folder first, and takes pasted text there too.
        let terminal = terminal(&panel, terminal_id, cx);
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"\x1b[?2004hTrust this folder?", cx)
        });
        cx.run_until_parked();
        assert_eq!(typed(&panel, terminal_id, cx), "");
        terminal_id
    };

    let claude = start("claude", cx);
    report(&panel, claude, ReportedState::Ready, cx);
    assert_eq!(typed(&panel, claude, cx), "\x1b[200~Fix the bug\x1b[201~");

    // Codex says nothing before its first turn, and asks about the reports the first time.
    let see_codex = |terminal_id: TerminalId, cx: &mut VisualTestContext| {
        let terminal = terminal(&panel, terminal_id, cx);
        panel.update_in(cx, |panel, window, cx| {
            let agent_terminal = panel.terminals.get_mut(&terminal_id).unwrap();
            agent_terminal.last_observed_program = Some("codex".into());
            panel.terminal_progressed(terminal_id, &terminal, window, cx);
        });
        cx.run_until_parked();
    };
    let codex = start("codex", cx);
    see_codex(codex, cx);
    assert_eq!(typed(&panel, codex, cx), "");
    panel.read_with(cx, |panel, _| {
        assert!(!panel.pending_terminal_tasks.contains_key(&codex));
    });
    report(&panel, codex, ReportedState::Done, cx);

    let codex = start("codex", cx);
    see_codex(codex, cx);
    assert_eq!(typed(&panel, codex, cx), "\x1b[200~Fix the bug\x1b[201~");
}

fn use_shell(program: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.terminal.get_or_insert_default().project.shell =
                    Some(settings::Shell::Program(program.to_string()));
            });
        });
    });
}

/// Starts a session as a script does, behind the one that the panel shows.
fn start_behind(
    panel: &Entity<AgentPanel>,
    prompt: &str,
    cx: &mut VisualTestContext,
) -> TerminalId {
    let conversation = panel
        .update_in(cx, |panel, window, cx| {
            panel.start_session_terminal(
                SessionTerminal {
                    agent: TerminalAgent::by_id("claude"),
                    options: Default::default(),
                    title: "From a script".into(),
                    task: prompt.into(),
                    sends_task: true,
                    working_directory: PathBuf::from("/project"),
                    focus: false,
                },
                window,
                cx,
            )
        })
        .unwrap();
    cx.run_until_parked();
    let SessionConversation::Terminal(terminal_id) = conversation else {
        panic!("expected a terminal");
    };
    terminal_id
}

#[gpui::test]
async fn test_a_prompt_that_must_be_typed_is_sent_once_the_agent_is_ready(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    use_shell("cmd.exe", cx);
    let shown = insert(&panel, "claude", "Shown", cx);

    let terminal_id = start_behind(&panel, "Fix the bug", cx);
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.active_terminal_id(), Some(shown));
    });
    assert!(!typed(&panel, terminal_id, cx).contains("PROMPT"));
    // The questions about the folder come first, for as long as the user needs.
    let terminal = terminal(&panel, terminal_id, cx);
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(b"\x1b[?2004hTrust this folder?", cx)
    });
    cx.executor().advance_clock(Duration::from_secs(600));
    cx.run_until_parked();
    assert_eq!(typed(&panel, terminal_id, cx), "");

    report(&panel, terminal_id, ReportedState::Ready, cx);
    assert_eq!(
        typed(&panel, terminal_id, cx),
        "\x1b[200~Fix the bug\x1b[201~"
    );
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(typed(&panel, terminal_id, cx), "\r");
    // The agent took the key for a part of the text, or is slow to say that it has the task.
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert_eq!(typed(&panel, terminal_id, cx), "\r");
    report(&panel, terminal_id, ReportedState::Working, cx);
    cx.executor().advance_clock(Duration::from_secs(600));
    cx.run_until_parked();
    assert_eq!(typed(&panel, terminal_id, cx), "");
}

#[gpui::test]
async fn test_a_command_of_the_agent_gets_enter_once(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    use_shell("cmd.exe", cx);
    insert(&panel, "claude", "Shown", cx);
    for command in ["/resume", " /model opus", "!npm init", "#note"] {
        let terminal_id = start_behind(&panel, command, cx);
        terminal(&panel, terminal_id, cx)
            .update(cx, |terminal, cx| terminal.write_output(b"\x1b[?2004h", cx));
        typed(&panel, terminal_id, cx);
        report(&panel, terminal_id, ReportedState::Ready, cx);
        cx.executor().advance_clock(SEND_DELAY);
        cx.run_until_parked();
        assert_eq!(
            typed(&panel, terminal_id, cx),
            format!("\x1b[200~{command}\x1b[201~\r")
        );
        // Its menu is open now, and the agent still says that it is ready.
        for _ in 0..5 {
            cx.executor().advance_clock(SEND_INTERVAL);
            cx.run_until_parked();
        }
        assert_eq!(typed(&panel, terminal_id, cx), "", "{command}");
    }
}

#[gpui::test]
async fn test_a_terminal_that_never_opens_is_given_up(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let terminal_id = TerminalId::new();
    let started = panel.update_in(cx, |panel, window, cx| {
        let agent = TerminalAgent::by_id("claude").unwrap();
        panel
            .terminal_agents
            .sessions
            .insert(terminal_id, AgentSession::new(agent, None));
        let session = SessionConversation::Terminal(terminal_id);
        panel.wait_for_start(session, window.window_handle(), cx)
    });
    cx.run_until_parked();
    assert!(!started.is_ready());
    for _ in 0..START_TIMEOUT.as_millis() / START_CHECK_INTERVAL.as_millis() {
        cx.executor().advance_clock(START_CHECK_INTERVAL);
        cx.run_until_parked();
    }
    assert!(started.is_ready());
    assert_eq!(
        started.await.unwrap_err().to_string(),
        "The terminal of the agent did not open in time."
    );
    panel.read_with(cx, |panel, _| assert!(!panel.starts_agent(terminal_id)));
}

#[cfg(windows)]
#[gpui::test]
async fn test_a_prompt_goes_to_the_agent_with_its_command(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    install(&panel, &["claude"], cx).await;
    use_shell("pwsh.exe", cx);

    let prompt = "Fix \"it\"\nand test it";
    let terminal_id = start_behind(&panel, prompt, cx);
    let command = typed(&panel, terminal_id, cx);
    assert!(
        command.ends_with(" -- $env:FEATHER_AGENT_PROMPT\r"),
        "{command}"
    );
    panel.read_with(cx, |panel, _| {
        let variables = panel.terminal_variables(terminal_id);
        assert_eq!(variables["FEATHER_AGENT_PROMPT"], prompt);
        assert!(panel.pending_terminal_tasks.is_empty());
    });

    terminal(&panel, terminal_id, cx)
        .update(cx, |terminal, cx| terminal.write_output(b"\x1b[?2004h", cx));
    report(&panel, terminal_id, ReportedState::Ready, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(typed(&panel, terminal_id, cx), "");
}

#[gpui::test]
async fn test_only_agents_that_work_or_wait_outlive_the_window(cx: &mut TestAppContext) {
    let (panel, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let working = insert(&panel, "claude", "Working", cx);
    report(&panel, working, ReportedState::Working, cx);
    let waiting = insert(&panel, "codex", "Waiting", cx);
    report(&panel, waiting, ReportedState::Waiting, cx);
    let with_command = insert(&panel, "claude", "Server", cx);
    report(&panel, with_command, ReportedState::Done, cx);
    let done = insert(&panel, "claude", "Done", cx);
    report(&panel, done, ReportedState::Done, cx);
    let silent = insert(&panel, "gemini", "Silent", cx);

    panel.read_with(cx, |panel, cx| {
        let silent_view = panel.terminals[&silent].view.clone();
        assert_eq!(panel.terminals_without_reports(cx), [silent_view]);
        assert_eq!(panel.agent_sessions(cx).len(), 4);
    });
    panel.update_in(cx, |panel, window, cx| {
        panel.end_terminals(&[SessionConversation::Terminal(with_command)], window, cx);
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, cx| {
        for (terminal_id, is_kept) in [
            (working, true),
            (waiting, true),
            (with_command, true),
            (done, false),
            (silent, false),
        ] {
            assert_eq!(panel.has_terminal(terminal_id), is_kept);
        }
        // The list of threads still has the one that is done, with its conversation.
        let store = TerminalThreadMetadataStore::global(cx).read(cx);
        let saved = store
            .entry(done)
            .and_then(|metadata| metadata.agent.clone());
        assert_eq!(
            saved.and_then(|agent| agent.conversation),
            Some("conversation-1".into())
        );
    });
}
