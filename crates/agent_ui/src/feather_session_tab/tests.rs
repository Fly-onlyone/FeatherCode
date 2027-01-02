use super::{
    background_projects::{UNLOAD_DELAY, load_project},
    *,
};
use crate::{
    conversation_view::ThreadView,
    terminal_thread_metadata_store::AgentInTerminal,
    test_support::{init_test, open_thread_with_connection, send_message},
};
use acp_thread::StubAgentConnection;
use feather_terminal_agents::ReportedState;
use gpui::{SystemNotificationResponse, TestAppContext, UpdateGlobal as _, VisualTestContext};
use project::{FakeFs, WorktreePaths};
use serde_json::json;
use settings::NotifyWhenAgentWaiting;
use std::path::Path;
use util::path;
use workspace::{SaveIntent, SessionTabs, notifications::NotificationId};

struct TestWindow {
    multi_workspace: Entity<MultiWorkspace>,
    workspace: Entity<Workspace>,
    panel: Entity<AgentPanel>,
    fs: Arc<FakeFs>,
}

/// A window with the project "shown". The project "other" is only on the disk.
async fn open_window(cx: &mut TestAppContext) -> (TestWindow, VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/shown"), json!({ "file.txt": "shown" }))
        .await;
    fs.insert_tree(path!("/other"), json!({ "file.txt": "other" }))
        .await;
    cx.update(|cx| {
        // Without it the test platform shows no toast.
        cx.set_app_identity("feathercode.test", "Feather");
        <dyn Fs>::set_global(fs.clone(), cx);
        ThreadStore::init_global(cx);
        ThreadMetadataStore::init_global(cx);
        SessionStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
        AgentSettings::override_global(
            AgentSettings {
                notify_when_agent_waiting: NotifyWhenAgentWaiting::Always,
                ..AgentSettings::get_global(cx).clone()
            },
            cx,
        );
        cx.set_global(SessionTabs {
            toggle_list: |_, _| {},
            focus_list: |_, _| {},
            step: |_, _, _| {},
        });
        // Every workspace gets the panel, also one that is loaded in the background.
        cx.observe_new(|workspace: &mut Workspace, window, cx| {
            let Some(window) = window else {
                return;
            };
            let panel = cx.new(|cx| AgentPanel::new(workspace, window, cx));
            workspace.add_panel(panel, window, cx);
        })
        .detach();
    });
    cx.run_until_parked();
    let (window, cx) = open_project(path!("/shown"), fs, cx).await;
    (window, cx)
}

async fn open_project(
    folder: &str,
    fs: Arc<FakeFs>,
    cx: &mut TestAppContext,
) -> (TestWindow, VisualTestContext) {
    let project = Project::test(fs.clone(), [Path::new(folder)], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let multi_workspace = window.root(cx).unwrap();
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let panel = panel_of(&workspace, &mut cx);
    let window = TestWindow {
        multi_workspace,
        workspace,
        panel,
        fs,
    };
    (window, cx)
}

fn panel_of(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<AgentPanel> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.panel::<AgentPanel>(cx).unwrap()
    })
}

fn tabs(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<Entity<AgentSessionTab>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<AgentSessionTab>(cx).collect()
    })
}

fn sessions(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<SessionConversation> {
    let tabs = tabs(workspace, cx);
    cx.update(|_, cx| tabs.iter().map(|tab| tab.read(cx).session()).collect())
}

fn start_terminal(
    panel: &Entity<AgentPanel>,
    title: &str,
    cx: &mut VisualTestContext,
) -> TerminalId {
    let terminal_id = panel
        .update_in(cx, |panel, window, cx| {
            panel.insert_test_agent_terminal("claude", title, window, cx)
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

/// A session of an earlier run, whose agent had a conversation in a terminal.
fn save_terminal(folder: &str, title: &str, cx: &mut VisualTestContext) -> SessionConversation {
    let terminal_id = TerminalId::new();
    cx.update(|_, cx| {
        TerminalThreadMetadataStore::global(cx).update(cx, |store, cx| {
            store.save(
                TerminalThreadMetadata {
                    terminal_id,
                    title: title.to_string().into(),
                    custom_title: Some(title.to_string().into()),
                    created_at: Utc::now(),
                    worktree_paths: WorktreePaths::from_folder_paths(&PathList::new(&[folder])),
                    remote_connection: None,
                    working_directory: Some(PathBuf::from(folder)),
                    agent: Some(AgentInTerminal {
                        id: "claude".into(),
                        conversation: Some("conversation-1".into()),
                    }),
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    SessionConversation::Terminal(terminal_id)
}

fn project_at(folder: &str) -> SessionProject {
    SessionProject {
        folders: PathList::new(&[folder]),
        remote: None,
    }
}

/// Opens the session as the list does, while the workspace is being updated.
async fn open(
    window: &TestWindow,
    session: SessionConversation,
    folder: &str,
    focus: bool,
    cx: &mut VisualTestContext,
) -> Result<Entity<AgentSessionTab>> {
    let opening = window.workspace.update_in(cx, |_, window, cx| {
        open_session(session, project_at(folder), focus, window, cx)
    });
    cx.run_until_parked();
    opening.await
}

async fn close(tab: &Entity<AgentSessionTab>, cx: &mut VisualTestContext) {
    let closing = cx.update(|window, cx| {
        let workspace = tab.read(cx).shown_in.upgrade().unwrap();
        let pane = workspace.read(cx).pane_for(tab).unwrap();
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(tab.entity_id(), SaveIntent::Close, window, cx)
        })
    });
    closing.await.unwrap();
    cx.run_until_parked();
}

async fn open_file(
    workspace: &Entity<Workspace>,
    path: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let opening = workspace.update_in(cx, |workspace, window, cx| {
        let path = workspace
            .project()
            .read(cx)
            .find_project_path(path, cx)
            .unwrap();
        workspace.open_path(path, None, true, window, cx)
    });
    cx.run_until_parked();
    let editor = opening.await.unwrap().downcast::<Editor>().unwrap();
    cx.run_until_parked();
    editor
}

fn open_projects(window: &TestWindow, cx: &mut VisualTestContext) -> usize {
    window.multi_workspace.read_with(cx, |multi_workspace, _| {
        multi_workspace.workspaces().count()
    })
}

fn is_unread(session: SessionConversation, cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| super::is_unread(session, cx))
}

#[gpui::test]
async fn test_every_way_to_a_session_opens_one_tab(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let workspace = &window.workspace;
    assert!(tabs(workspace, cx).is_empty());

    // The keys and menus that focus, show or toggle the panel.
    let requests: [fn(&mut Workspace, &mut Window, &mut Context<Workspace>); 5] = [
        |workspace, window, cx| AgentPanel::toggle_focus(workspace, &ToggleFocus, window, cx),
        |workspace, window, cx| AgentPanel::focus(workspace, &FocusAgent, window, cx),
        |workspace, window, cx| AgentPanel::toggle(workspace, &Toggle, window, cx),
        |workspace, window, cx| workspace.open_panel::<AgentPanel>(window, cx),
        |workspace, window, cx| workspace.reveal_panel::<AgentPanel>(window, cx),
    ];
    for ask in requests {
        workspace.update_in(cx, |workspace, window, cx| ask(workspace, window, cx));
        cx.run_until_parked();
        assert_eq!(tabs(workspace, cx).len(), 1);
    }
    let right_dock_is_open = workspace.read_with(cx, |workspace, cx| {
        workspace.right_dock().read(cx).is_open()
    });
    assert!(!right_dock_is_open);

    // The settings need no session, and a new thread takes the empty one that is there.
    cx.dispatch_action(OpenSettings);
    cx.dispatch_action(NewThread);
    cx.run_until_parked();
    assert_eq!(tabs(workspace, cx).len(), 1);

    // A link to the agent, which focuses the panel and starts a thread right after.
    workspace.update_in(cx, |workspace, window, cx| {
        let panel = workspace.focus_panel::<AgentPanel>(window, cx).unwrap();
        panel.update(cx, |panel, cx| {
            panel.new_agent_thread_with_external_source_prompt(None, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(tabs(workspace, cx).len(), 2);

    // A session that starts in a terminal.
    let terminal_id = workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<AgentPanel>(window, cx);
        window_panel(workspace, cx).update(cx, |panel, cx| {
            panel
                .insert_test_agent_terminal("claude", "Fix it", window, cx)
                .unwrap()
        })
    });
    cx.run_until_parked();
    let session = SessionConversation::Terminal(terminal_id);
    assert_eq!(tabs(workspace, cx).len(), 3);
    assert_eq!(
        sessions(workspace, cx)
            .iter()
            .filter(|shown| **shown == session)
            .count(),
        1
    );

    // Going back to a session that the panel holds, as a mention or a review does.
    workspace.update_in(cx, |workspace, window, cx| {
        window_panel(workspace, cx).update(cx, |panel, cx| {
            assert!(panel.show_session(session, window, cx));
        });
    });
    cx.run_until_parked();
    assert_eq!(tabs(workspace, cx).len(), 3);
    let tab = tabs(workspace, cx)
        .into_iter()
        .find(|tab| tab.read_with(cx, |tab, _| tab.session() == session))
        .unwrap();
    cx.update(|window, cx| {
        assert!(tab.focus_handle(cx).contains_focused(window, cx));
        assert!(
            window_panel(workspace.read(cx), cx)
                .read(cx)
                .contains_focus(window, cx)
        );
    });
}

fn window_panel(workspace: &Workspace, cx: &App) -> Entity<AgentPanel> {
    workspace.panel::<AgentPanel>(cx).unwrap()
}

#[gpui::test]
async fn test_closing_a_tab_does_not_end_the_agent(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let connection = StubAgentConnection::new();
    open_thread_with_connection(&window.panel, connection, cx);
    send_message(&window.panel, cx);
    let thread = window.panel.read_with(cx, |panel, cx| {
        SessionConversation::Thread(panel.active_thread_id(cx).unwrap())
    });
    let terminal_id = start_terminal(&window.panel, "Fix it", cx);
    report(&window.panel, terminal_id, ReportedState::Working, cx);
    let terminal = SessionConversation::Terminal(terminal_id);
    assert_eq!(sessions(&window.workspace, cx).len(), 2);

    for tab in tabs(&window.workspace, cx) {
        close(&tab, cx).await;
    }
    assert!(tabs(&window.workspace, cx).is_empty());
    window.panel.read_with(cx, |panel, cx| {
        let loaded = panel.loaded_sessions(cx);
        for session in [thread, terminal] {
            let loaded = loaded
                .iter()
                .find(|loaded| loaded.conversation == session)
                .unwrap();
            assert_eq!(loaded.work, ThreadWork::Working);
        }
    });

    open(&window, terminal, path!("/shown"), true, cx)
        .await
        .unwrap();
    assert_eq!(sessions(&window.workspace, cx), [terminal]);
    window.panel.read_with(cx, |panel, _| {
        assert_eq!(
            panel.agent_state(terminal_id),
            Some(TerminalAgentState::Working)
        );
    });
}

#[gpui::test]
async fn test_a_thread_that_was_never_used_goes_with_its_tab(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    window.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<AgentPanel>(window, cx);
    });
    cx.run_until_parked();
    let tab = tabs(&window.workspace, cx).remove(0);
    let session = tab.read_with(cx, |tab, _| tab.session());
    close(&tab, cx).await;
    window.panel.read_with(cx, |panel, cx| {
        assert!(matches!(
            panel.session_content(session, cx),
            SessionContent::None
        ));
        assert!(panel.current_session(cx).is_none());
    });
}

#[gpui::test]
async fn test_moving_a_tab_to_another_pane_does_not_close_it(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    window.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<AgentPanel>(window, cx);
    });
    cx.run_until_parked();
    let tab = tabs(&window.workspace, cx).remove(0);
    window.workspace.update_in(cx, |workspace, window, cx| {
        let source = workspace.active_pane().clone();
        let destination =
            workspace.split_pane(source.clone(), workspace::SplitDirection::Right, window, cx);
        workspace::move_item(&source, &destination, tab.entity_id(), 0, true, window, cx);
    });
    cx.run_until_parked();
    let session = tab.read_with(cx, |tab, _| tab.session());
    assert_eq!(sessions(&window.workspace, cx), [session]);
    window.panel.read_with(cx, |panel, cx| {
        assert!(matches!(
            panel.session_content(session, cx),
            SessionContent::Thread(_)
        ));
    });
}

#[gpui::test]
async fn test_a_restored_tab_starts_its_agent_only_when_it_is_shown(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let workspace_id = WorkspaceId::from_i64(1);
    let saved = ["First", "Second"].map(|title| save_terminal(path!("/shown"), title, cx));
    let db = cx.update(|_, cx| SessionStore::global(cx).read(cx).db().clone());
    let mut restored = Vec::new();
    for (item_id, session) in saved.into_iter().enumerate() {
        let item_id = item_id as ItemId;
        let folders = PathList::new(&[path!("/shown")]);
        db.save_tab(workspace_id, item_id, session, folders)
            .await
            .unwrap();
        let restoring = window.workspace.update_in(cx, |workspace, window, cx| {
            AgentSessionTab::deserialize(
                workspace.project().clone(),
                workspace.weak_handle(),
                workspace_id,
                item_id,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        restored.push(restoring.await.unwrap());
    }
    window.workspace.update_in(cx, |workspace, window, cx| {
        for tab in &restored {
            workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
        }
    });
    cx.run_until_parked();

    let started = |cx: &mut VisualTestContext| {
        window.panel.read_with(cx, |panel, _| {
            saved.map(|session| match session {
                SessionConversation::Terminal(terminal_id) => panel.has_terminal(terminal_id),
                SessionConversation::Thread(_) => false,
            })
        })
    };
    assert_eq!(started(cx), [false, true]);
    restored[0].read_with(cx, |tab, cx| {
        assert_eq!(tab.tab_content_text(0, cx), "First");
    });

    window.workspace.update_in(cx, |workspace, window, cx| {
        workspace.activate_item(&restored[0], true, true, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(started(cx), [true, true]);
}

#[gpui::test]
async fn test_a_restored_tab_leaves_a_session_alone_that_runs_elsewhere(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let session = save_terminal(path!("/shown"), "First", cx);
    cx.update(|_, cx| cx.set_global(RunsElsewhere(|_, _, _| Task::ready(true))));
    let tab = cx.update(|window, cx| new_tab(session, project_at(path!("/shown")), window, cx));
    window.workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
    });
    cx.run_until_parked();
    let is_started = |cx: &mut VisualTestContext| {
        window.panel.read_with(cx, |panel, _| match session {
            SessionConversation::Terminal(terminal_id) => panel.has_terminal(terminal_id),
            SessionConversation::Thread(_) => false,
        })
    };
    assert!(!is_started(cx));
    tab.read_with(cx, |tab, _| {
        assert!(matches!(tab.state, TabState::Ended));
        assert!(tab.runs_elsewhere);
    });

    // The user has read what can happen.
    tab.update_in(cx, |tab, window, cx| tab.continue_session(window, cx));
    cx.run_until_parked();
    assert!(is_started(cx));
    tab.read_with(cx, |tab, _| assert!(matches!(tab.state, TabState::Open)));
}

#[gpui::test]
async fn test_a_session_of_another_project_opens_in_this_window(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let session = save_terminal(path!("/other"), "Elsewhere", cx);
    let tab = open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    cx.run_until_parked();

    let owner = tab.read_with(cx, |tab, _| tab.owner().unwrap());
    assert_ne!(owner, window.workspace);
    assert_eq!(sessions(&window.workspace, cx), [session]);
    assert!(tabs(&owner, cx).is_empty());
    window.multi_workspace.read_with(cx, |multi_workspace, cx| {
        assert_eq!(multi_workspace.workspace(), &window.workspace);
        assert!(multi_workspace.is_in_background(&owner));
        assert_eq!(owner.read(cx).presenter().as_ref(), Some(&window.workspace));
    });

    // Two clicks load the project once, and a second session of it uses the same.
    let second = save_terminal(path!("/other"), "Elsewhere too", cx);
    let openings = window.workspace.update_in(cx, |_, window, cx| {
        [(); 2].map(|_| open_session(second, project_at(path!("/other")), true, window, cx))
    });
    cx.run_until_parked();
    for opening in openings {
        opening.await.unwrap();
    }
    assert_eq!(open_projects(&window, cx), 2);
    assert_eq!(sessions(&window.workspace, cx).len(), 2);

    // What the session says is visible here, also while this workspace is being updated.
    struct Message;
    window.workspace.update_in(cx, |_, _, cx| {
        owner.update(cx, |owner, cx| {
            owner.show_toast(
                workspace::Toast::new(NotificationId::unique::<Message>(), "Look here"),
                cx,
            );
        });
    });
    cx.run_until_parked();
    let id = NotificationId::unique::<Message>();
    window
        .workspace
        .read_with(cx, |workspace, _| assert!(workspace.has_notification(&id)));
    owner.read_with(cx, |owner, _| assert!(!owner.has_notification(&id)));
}

#[gpui::test]
async fn test_a_file_of_another_project_opens_here_and_is_saved_there(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let session = save_terminal(path!("/other"), "Elsewhere", cx);
    let tab = open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    let owner = tab.read_with(cx, |tab, _| tab.owner().unwrap());

    let editor = open_file(&owner, path!("/other/file.txt"), cx).await;
    window.workspace.read_with(cx, |workspace, cx| {
        assert_eq!(workspace.active_item_as::<Editor>(cx), Some(editor.clone()));
    });
    owner.read_with(cx, |owner, cx| assert_eq!(owner.items(cx).count(), 0));
    editor.update_in(cx, |editor, window, cx| {
        assert_eq!(editor.text(cx), "other");
        editor.set_text("changed", window, cx);
    });
    let saving = window.workspace.update_in(cx, |workspace, window, cx| {
        workspace.save_active_item(SaveIntent::Save, window, cx)
    });
    cx.run_until_parked();
    saving.await.unwrap();
    let read = async |path: &str| window.fs.load(Path::new(path)).await.unwrap();
    // Saving adds a line end, which depends on the system.
    assert_eq!(read(path!("/other/file.txt")).await.trim_end(), "changed");
    assert_eq!(read(path!("/shown/file.txt")).await, "shown");
}

#[gpui::test]
async fn test_the_user_can_type_while_a_project_loads(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let editor = open_file(&window.workspace, path!("/shown/file.txt"), cx).await;
    editor.update_in(cx, |editor, window, cx| editor.set_text("", window, cx));
    let session = save_terminal(path!("/other"), "Elsewhere", cx);

    let opening = window.workspace.update_in(cx, |_, window, cx| {
        open_session(session, project_at(path!("/other")), false, window, cx)
    });
    for text in ["a", "b", "c"] {
        cx.executor().tick();
        cx.simulate_input(text);
    }
    cx.run_until_parked();
    opening.await.unwrap();
    cx.simulate_input("d");
    editor.read_with(cx, |editor, cx| assert_eq!(editor.text(cx), "abcd"));
    assert_eq!(sessions(&window.workspace, cx), [session]);
}

#[gpui::test]
async fn test_a_project_is_unloaded_some_time_after_its_last_tab(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let session = save_terminal(path!("/other"), "Elsewhere", cx);
    let tab = open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    let owner = tab.read_with(cx, |tab, _| tab.owner().unwrap());
    let panel = panel_of(&owner, cx);
    let SessionConversation::Terminal(terminal_id) = session else {
        unreachable!();
    };
    drop(owner);
    let wait = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(UNLOAD_DELAY + Duration::from_secs(1));
        cx.run_until_parked();
    };

    wait(cx);
    assert_eq!(open_projects(&window, cx), 2, "its tab is open");

    report(&panel, terminal_id, ReportedState::Working, cx);
    close(&tab, cx).await;
    drop(tab);
    wait(cx);
    assert_eq!(open_projects(&window, cx), 2, "its agent works");

    report(&panel, terminal_id, ReportedState::Waiting, cx);
    wait(cx);
    assert_eq!(open_projects(&window, cx), 2, "its agent waits");

    report(&panel, terminal_id, ReportedState::Done, cx);
    drop(panel);
    wait(cx);
    assert_eq!(open_projects(&window, cx), 1);

    // The session is still in the list, and its project is loaded again.
    open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    assert_eq!(open_projects(&window, cx), 2);
}

#[gpui::test]
async fn test_a_kept_session_keeps_its_project_after_its_tab_closed(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| cx.set_global(crate::ClosedWindowsGoOn));
    let session = save_terminal(path!("/other"), "Elsewhere", cx);
    let tab = open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    let owner = tab.read_with(cx, |tab, _| tab.owner().unwrap());
    let panel = panel_of(&owner, cx);
    let SessionConversation::Terminal(terminal_id) = session else {
        unreachable!();
    };
    drop(owner);
    report(&panel, terminal_id, ReportedState::Done, cx);
    let keep = |keeps_running: bool, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            SessionStore::global(cx).update(cx, |store, cx| {
                store.update_extras(session, |extras| extras.keeps_running = keeps_running, cx);
            });
        });
    };
    let wait = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(UNLOAD_DELAY + Duration::from_secs(1));
        cx.run_until_parked();
    };

    keep(true, cx);
    close(&tab, cx).await;
    drop(tab);
    wait(cx);
    wait(cx);
    assert_eq!(open_projects(&window, cx), 2, "the user keeps its session");

    keep(false, cx);
    let keeper = panel.update(cx, |panel, cx| panel.session_keeper(terminal_id, cx));
    let until = chrono::Local::now() + chrono::TimeDelta::hours(1);
    cx.update(|_, cx| keeper.keep("waits for a message".into(), until, cx))
        .unwrap();
    drop(panel);
    wait(cx);
    assert_eq!(open_projects(&window, cx), 2, "its agent keeps its session");

    cx.update(|_, cx| keeper.release(cx)).unwrap();
    wait(cx);
    assert_eq!(open_projects(&window, cx), 1);
}

#[gpui::test]
async fn test_an_unsaved_file_keeps_a_project_loaded(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let loading = cx.update(|window, cx| load_project(project_at(path!("/other")), window, cx));
    cx.run_until_parked();
    let owner = loading.await.unwrap();
    let opening = owner.update(cx, |owner, cx| {
        let path = Path::new(path!("/other/file.txt"));
        owner
            .project()
            .update(cx, |project, cx| project.open_local_buffer(path, cx))
    });
    cx.run_until_parked();
    let buffer = opening.await.unwrap();
    buffer.update(cx, |buffer, cx| buffer.set_text("not saved", cx));
    cx.executor().advance_clock(UNLOAD_DELAY * 3);
    cx.run_until_parked();
    assert_eq!(open_projects(&window, cx), 2);
}

struct Question(FocusHandle);

impl EventEmitter<gpui::DismissEvent> for Question {}

impl Focusable for Question {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.0.clone()
    }
}

impl workspace::ModalView for Question {}

impl Render for Question {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.0)
    }
}

#[gpui::test]
async fn test_a_project_stays_loaded_while_a_dialog_asks_about_it(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let loading = cx.update(|window, cx| load_project(project_at(path!("/other")), window, cx));
    cx.run_until_parked();
    let owner = loading.await.unwrap();
    owner.update_in(cx, |owner, window, cx| {
        owner.toggle_modal(window, cx, |_, cx| Question(cx.focus_handle()));
    });
    drop(owner);
    cx.run_until_parked();
    window.workspace.update_in(cx, |workspace, window, cx| {
        assert!(workspace.has_active_modal(window, cx));
    });
    for _ in 0..3 {
        cx.executor()
            .advance_clock(UNLOAD_DELAY + Duration::from_secs(1));
        cx.run_until_parked();
    }
    assert_eq!(open_projects(&window, cx), 2);

    window.workspace.update_in(cx, |workspace, window, cx| {
        workspace.hide_modal(window, cx);
    });
    cx.executor()
        .advance_clock(UNLOAD_DELAY + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(open_projects(&window, cx), 1);
}

#[gpui::test]
async fn test_the_tab_stays_when_the_project_of_its_session_is_closed(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let session = save_terminal(path!("/other"), "Elsewhere", cx);
    let tab = open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    let owner = tab.read_with(cx, |tab, _| tab.owner().unwrap());
    // When a worktree is removed, its project leaves the window, and then its sessions go.
    window.multi_workspace.update(cx, |multi_workspace, cx| {
        assert!(multi_workspace.unload_background(&owner, cx));
    });
    cx.update(|_, cx| {
        let SessionConversation::Terminal(terminal_id) = session else {
            unreachable!();
        };
        TerminalThreadMetadataStore::global(cx)
            .update(cx, |store, cx| store.delete(terminal_id, cx));
    });
    cx.run_until_parked();
    assert_eq!(sessions(&window.workspace, cx), [session]);
    tab.read_with(cx, |tab, cx| {
        assert!(matches!(tab.state, TabState::Ended));
        assert_eq!(tab.tab_content_text(0, cx), "Elsewhere");
    });
}

#[gpui::test]
async fn test_a_session_opens_in_the_window_of_its_project(cx: &mut TestAppContext) {
    let (first, mut first_cx) = open_window(cx).await;
    let (second, mut second_cx) = open_project(path!("/other"), first.fs.clone(), cx).await;
    let session = save_terminal(path!("/other"), "Elsewhere", &mut first_cx);
    let tab = open(&first, session, path!("/other"), true, &mut first_cx)
        .await
        .unwrap();
    assert!(tabs(&first.workspace, &mut first_cx).is_empty());
    assert_eq!(sessions(&second.workspace, &mut second_cx), [session]);
    assert_eq!(
        tab.read_with(&second_cx, |tab, _| tab.owner()),
        Some(second.workspace.clone())
    );
    assert_eq!(open_projects(&first, &mut first_cx), 1);
}

#[gpui::test]
async fn test_a_toast_opens_the_session_without_a_change_of_the_project(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let session = save_terminal(path!("/other"), "Elsewhere", cx);
    let SessionConversation::Terminal(terminal_id) = session else {
        unreachable!();
    };
    let tab = open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    let panel = tab.read_with(cx, |tab, _| tab.panel.upgrade().unwrap());

    // In front of the user it is a toast too, but nothing that is still to be read.
    report(&panel, terminal_id, ReportedState::Working, cx);
    assert!(cx.delivered_system_notifications().is_empty());
    report(&panel, terminal_id, ReportedState::Done, cx);
    assert_eq!(cx.delivered_system_notifications().len(), 1);
    assert!(!is_unread(session, cx), "the user sees the session");

    // Another tab is in front of it.
    open_file(&window.workspace, path!("/shown/file.txt"), cx).await;
    report(&panel, terminal_id, ReportedState::Working, cx);
    report(&panel, terminal_id, ReportedState::Done, cx);
    let toasts = cx.delivered_system_notifications();
    assert_eq!(toasts.len(), 1);
    assert!(is_unread(session, cx));
    let icon_state = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        tab.read_with(cx, |tab, cx| tab.tab_icon_state(cx))
    };
    assert_eq!(icon_state(cx), Some(TabIconState::Unread));

    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: toasts[0].tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    window.multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(multi_workspace.workspace(), &window.workspace);
    });
    window.workspace.read_with(cx, |workspace, cx| {
        assert_eq!(
            workspace.active_item_as::<AgentSessionTab>(cx),
            Some(tab.clone())
        );
    });
    assert_eq!(sessions(&window.workspace, cx), [session]);
    assert!(!is_unread(session, cx));
    assert_eq!(icon_state(cx), Some(TabIconState::Colored));
    assert!(cx.delivered_system_notifications().is_empty());
}

#[gpui::test]
async fn test_the_tab_of_a_paused_session_says_when_it_goes_on(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let session = save_terminal(path!("/other"), "Elsewhere", cx);
    let SessionConversation::Terminal(terminal_id) = session else {
        unreachable!();
    };
    let tab = open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    let panel = tab.read_with(cx, |tab, _| tab.panel.upgrade().unwrap());
    let tooltip = |cx: &mut VisualTestContext| {
        tab.read_with(cx, |tab, cx| tab.tab_tooltip_text(cx).unwrap().to_string())
    };
    open_file(&window.workspace, path!("/shown/file.txt"), cx).await;
    report(&panel, terminal_id, ReportedState::Working, cx);
    report(&panel, terminal_id, ReportedState::Done, cx);
    assert!(is_unread(session, cx));
    assert!(tooltip(cx).ends_with(" · Finished"));

    report(&panel, terminal_id, ReportedState::Working, cx);
    panel.update_in(cx, |panel, window, cx| {
        let resets_at = time_of_jobs() + chrono::TimeDelta::hours(2);
        panel.report_test_pause(terminal_id, resets_at, window, cx);
    });
    cx.run_until_parked();
    assert!(!is_unread(session, cx), "it goes on, and is not done");
    let text = tooltip(cx);
    assert!(
        text.contains(" · Goes on when the usage limit resets, "),
        "{text}"
    );
    report(&panel, terminal_id, ReportedState::Working, cx);
    assert!(tooltip(cx).ends_with(" · Working"));
}

#[gpui::test]
async fn test_archiving_and_deleting_a_session_closes_its_tab(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    open_thread_with_connection(&window.panel, StubAgentConnection::new(), cx);
    send_message(&window.panel, cx);
    let thread_id = window
        .panel
        .read_with(cx, |panel, cx| panel.active_thread_id(cx).unwrap());
    let terminal_id = start_terminal(&window.panel, "Fix it", cx);
    assert_eq!(tabs(&window.workspace, cx).len(), 2);

    cx.update(|_, cx| {
        ThreadMetadataStore::global(cx).update(cx, |store, cx| store.archive(thread_id, None, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        sessions(&window.workspace, cx),
        [SessionConversation::Terminal(terminal_id)]
    );

    window.panel.update_in(cx, |panel, window, cx| {
        panel.close_terminal_without_activating_draft(terminal_id, window, cx);
    });
    cx.run_until_parked();
    assert!(tabs(&window.workspace, cx).is_empty());
}

#[gpui::test]
async fn test_a_session_goes_on_after_its_terminal_ended(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let terminal_id = start_terminal(&window.panel, "Fix it", cx);
    report(&window.panel, terminal_id, ReportedState::Done, cx);
    window.panel.update(cx, |panel, cx| {
        panel.emit_test_terminal_close(terminal_id, cx);
    });
    cx.run_until_parked();
    let tab = tabs(&window.workspace, cx).remove(0);
    tab.read_with(cx, |tab, _| assert!(matches!(tab.state, TabState::Ended)));

    tab.update_in(cx, |tab, window, cx| tab.continue_session(window, cx));
    cx.run_until_parked();
    tab.read_with(cx, |tab, _| assert!(matches!(tab.state, TabState::Open)));
    window
        .panel
        .read_with(cx, |panel, _| assert!(panel.has_terminal(terminal_id)));
}

#[gpui::test]
async fn test_the_cost_of_a_thread_is_kept(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let connection = StubAgentConnection::new();
    open_thread_with_connection(&window.panel, connection.clone(), cx);
    let (thread_id, acp_session): (ThreadId, _) = window.panel.read_with(cx, |panel, cx| {
        let view: Entity<ThreadView> = panel.active_thread_view(cx).unwrap();
        let acp_session = view.read(cx).thread.read(cx).session_id().clone();
        (panel.active_thread_id(cx).unwrap(), acp_session)
    });
    cx.update(|_, cx| {
        use agent_client_protocol::v1::schema as acp_v1;
        connection.send_update(
            acp_session,
            acp_v1::SessionUpdate::UsageUpdate(
                acp_v1::UsageUpdate::new(5000, 10000).cost(acp_v1::Cost::new(0.42, "USD")),
            ),
            cx,
        );
    });
    cx.run_until_parked();
    let costs = cx.update(|_, cx| {
        let store = SessionStore::global(cx);
        store
            .read(cx)
            .extras(SessionConversation::Thread(thread_id))
            .costs
    });
    assert_eq!(
        costs,
        [StoredCost {
            picos: 420_000_000_000,
            currency: "USD".into(),
            source: CostSource::Agent,
        }]
    );
}

#[gpui::test]
async fn test_a_session_without_a_task_shows_no_toast_about_it(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    window.panel.update_in(cx, |panel, window, cx| {
        panel
            .start_session_terminal(
                SessionTerminal {
                    agent: TerminalAgent::by_id("claude"),
                    options: Default::default(),
                    title: SharedString::default(),
                    task: String::new(),
                    sends_task: false,
                    working_directory: PathBuf::from(path!("/shown")),
                    focus: true,
                },
                window,
                cx,
            )
            .unwrap();
        assert!(panel.pending_terminal_tasks.is_empty());
    });
    cx.run_until_parked();
    let tab = tabs(&window.workspace, cx).remove(0);
    tab.read_with(cx, |tab, cx| {
        assert_eq!(tab.tab_content_text(0, cx), "Claude Code");
    });
}

/// Puts Claude Code into a folder of the search path that terminals get.
async fn install_claude(window: &TestWindow, cx: &mut VisualTestContext) {
    let name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    window
        .fs
        .insert_tree(path!("/tools"), json!({ (name): "" }))
        .await;
    cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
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

/// Starts a session as a script does, in a project that is only on the disk.
async fn start_from_outside(
    folder: &str,
    cx: &mut VisualTestContext,
) -> (Entity<Workspace>, SessionConversation) {
    let loading = cx.update(|window, cx| load_project(project_at(folder), window, cx));
    cx.run_until_parked();
    let owner = loading.await.unwrap();
    let panel = panel_of(&owner, cx);
    let session = panel.update_in(cx, |panel, window, cx| {
        panel
            .start_session_terminal(
                SessionTerminal {
                    agent: TerminalAgent::by_id("claude"),
                    options: Default::default(),
                    title: "From a script".into(),
                    task: "Fix the bug".into(),
                    sends_task: true,
                    working_directory: PathBuf::from(folder),
                    focus: false,
                },
                window,
                cx,
            )
            .unwrap()
    });
    cx.run_until_parked();
    (owner, session)
}

fn asks_about_trust(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<workspace::security_modal::SecurityModal>(cx)
            .is_some()
    })
}

#[gpui::test]
async fn test_a_session_from_outside_leaves_the_user_alone(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        project::trusted_worktrees::init(Default::default(), cx);
    });
    install_claude(&window, cx).await;
    let workspace = &window.workspace;
    let first = start_terminal(&window.panel, "Director", cx);
    let director = tabs(workspace, cx).remove(0);
    let is_in_front = |cx: &mut VisualTestContext| {
        let active = workspace.read_with(cx, |workspace, cx| {
            workspace.active_item(cx).map(|item| item.item_id())
        });
        let has_focus =
            cx.update(|window, cx| director.focus_handle(cx).contains_focused(window, cx));
        active == Some(director.entity_id()) && has_focus
    };
    assert!(is_in_front(cx));

    // In the project on the screen, and in one that is neither open nor trusted.
    let (owner, session) = start_from_outside(path!("/shown"), cx).await;
    assert_eq!(owner, *workspace);
    assert!(is_in_front(cx));
    assert_eq!(tabs(workspace, cx).len(), 2);
    window.panel.read_with(cx, |panel, _| {
        assert_eq!(panel.active_terminal_id(), Some(first));
        assert_ne!(session, SessionConversation::Terminal(first));
    });

    let (owner, session) = start_from_outside(path!("/other"), cx).await;
    assert_ne!(owner, *workspace);
    assert!(is_in_front(cx));
    assert!(!asks_about_trust(&owner, cx));
    let tab = tabs(workspace, cx)
        .into_iter()
        .find(|tab| tab.read_with(cx, |tab, _| tab.session() == session))
        .unwrap();
    tab.read_with(cx, |tab, cx| {
        assert_eq!(tab.tab_content_text(0, cx), "From a script");
        assert!(tab.is_restricted(cx));
    });

    // The question comes when the user is there.
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.activate_item(&tab, true, true, window, cx);
    });
    assert!(asks_about_trust(&owner, cx));
}

#[gpui::test]
async fn test_a_project_that_the_user_opens_a_session_of_asks_about_trust(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        project::trusted_worktrees::init(Default::default(), cx);
    });
    let session = save_terminal(path!("/other"), "Earlier", cx);
    let tab = open(&window, session, path!("/other"), true, cx)
        .await
        .unwrap();
    let owner = tab.read_with(cx, |tab, _| tab.owner().unwrap());
    assert!(asks_about_trust(&owner, cx));
}

#[gpui::test]
async fn test_a_session_from_outside_that_cannot_start_leaves_nothing(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    start_terminal(&window.panel, "Director", cx);
    let saved = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            TerminalThreadMetadataStore::global(cx)
                .read(cx)
                .entries()
                .count()
        })
    };
    let saved_before = saved(cx);

    // The agent was removed after the check, so the launch fails when the session is there.
    let session = window.panel.update_in(cx, |panel, window, cx| {
        panel
            .start_session_terminal(
                SessionTerminal {
                    agent: TerminalAgent::by_id("claude"),
                    options: Default::default(),
                    title: "From a script".into(),
                    task: "Fix the bug".into(),
                    sends_task: true,
                    working_directory: PathBuf::from(path!("/shown")),
                    focus: false,
                },
                window,
                cx,
            )
            .unwrap()
    });
    let started = window.panel.update_in(cx, |panel, window, cx| {
        panel.wait_for_start(session, window.window_handle(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        started.await.unwrap_err().to_string(),
        "Claude Code is not installed on this computer."
    );
    cx.run_until_parked();
    assert_eq!(tabs(&window.workspace, cx).len(), 1);
    assert_eq!(saved(cx), saved_before);
    window.panel.read_with(cx, |panel, _| {
        assert_eq!(panel.terminals.len(), 1);
        assert!(panel.pending_terminal_tasks.is_empty());
        assert!(!panel.starts_agents());
    });
}

#[gpui::test]
async fn test_waiting_for_a_start_ends_when_the_window_closes(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    install_claude(&window, cx).await;

    let started = window.panel.update_in(cx, |panel, window, cx| {
        let session = panel
            .start_session_terminal(
                SessionTerminal {
                    agent: TerminalAgent::by_id("claude"),
                    options: Default::default(),
                    title: "From a script".into(),
                    task: "Fix the bug".into(),
                    sends_task: true,
                    working_directory: PathBuf::from(path!("/shown")),
                    focus: false,
                },
                window,
                cx,
            )
            .unwrap();
        let started = panel.wait_for_start(session, window.window_handle(), cx);
        // Before the terminal opens. The test holds the panel, as a start for a script does.
        window.remove_window();
        started
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(started.is_ready(), "nobody would ever answer the script");
    assert_eq!(
        started.await.unwrap_err().to_string(),
        "The window was closed before the agent started."
    );
    window.panel.read_with(cx, |panel, _| {
        assert!(panel.pending_terminal_tasks.is_empty());
        assert!(!panel.starts_agents());
    });
}

#[gpui::test]
async fn test_enter_is_not_pressed_again_after_a_visit_of_the_user(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    install_claude(&window, cx).await;
    cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.terminal.get_or_insert_default().project.shell =
                    Some(settings::Shell::Program("cmd.exe".to_string()));
            });
        });
    });
    let workspace = &window.workspace;
    start_terminal(&window.panel, "Director", cx);
    let director = tabs(workspace, cx).remove(0);
    let (_, session) = start_from_outside(path!("/shown"), cx).await;
    let SessionConversation::Terminal(terminal_id) = session else {
        panic!("expected a terminal");
    };
    let terminal = window.panel.read_with(cx, |panel, cx| {
        panel.terminals[&terminal_id]
            .view
            .read(cx)
            .terminal()
            .clone()
    });
    let typed = |cx: &mut VisualTestContext| {
        let input = terminal.update(cx, |terminal, _| terminal.take_input_log());
        String::from_utf8(input.concat()).unwrap()
    };
    terminal.update(cx, |terminal, cx| terminal.write_output(b"\x1b[?2004h", cx));
    typed(cx);
    report(&window.panel, terminal_id, ReportedState::Ready, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(typed(cx), "\x1b[200~Fix the bug\x1b[201~\r");
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert_eq!(typed(cx), "\r");

    // The user leaves half a sentence there, all between two attempts.
    let tab = tabs(workspace, cx)
        .into_iter()
        .find(|tab| tab.read_with(cx, |tab, _| tab.session() == session))
        .unwrap();
    for tab in [&tab, &director] {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.activate_item(tab, true, true, window, cx);
        });
        cx.run_until_parked();
    }
    cx.update(|window, cx| {
        assert!(director.focus_handle(cx).contains_focused(window, cx));
    });
    typed(cx);
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
    }
    assert_eq!(typed(cx), "");
}
