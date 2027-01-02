use super::*;
use acp_thread::{PermissionOptions, StubAgentConnection};
use agent_client_protocol::{v1::schema as acp_v1, v2::schema as acp_v2};
use agent_ui::{
    TerminalId,
    test_support::{
        active_session_id, open_thread_with_connection, open_thread_with_server, send_message,
    },
};
use chrono::{DateTime, Local, TimeDelta};
use feather_terminal_agents::ReportedState;
use gpui::{
    AppContext as _, SystemNotification, SystemNotificationResponse, TestAppContext,
    UpdateGlobal as _, VisualTestContext,
};
use serde_json::json;
use settings::{OpenProjectIn, SettingsStore, UnknownJobsOnClose};
use std::{cell::RefCell, sync::Arc, sync::atomic::AtomicUsize};
use util::path;
use workspace::{CloseProject, CloseWindow, OpenMode, RemovalIntent, WorkspaceMatching};

/// No process has this id, so ending it does nothing.
const NO_PROCESS: u32 = u32::MAX - 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Hidden,
    Shown,
}

#[derive(Default)]
struct TestVisibility(RefCell<Vec<(Change, WindowHandle<MultiWorkspace>)>>);

impl WindowVisibility for TestVisibility {
    fn hide(&self, window: WindowHandle<MultiWorkspace>, _: &mut AsyncApp) -> Result<()> {
        self.0.borrow_mut().push((Change::Hidden, window));
        Ok(())
    }

    fn show(&self, window: WindowHandle<MultiWorkspace>, _: &mut AsyncApp) -> Result<()> {
        self.0.borrow_mut().push((Change::Shown, window));
        Ok(())
    }
}

struct Fixture {
    app_state: Arc<AppState>,
    visibility: Rc<TestVisibility>,
}

struct TestProject {
    window: WindowHandle<MultiWorkspace>,
    panel: Entity<AgentPanel>,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        Self::with_status(None, cx)
    }

    fn with_status(status_path: Option<PathBuf>, cx: &mut TestAppContext) -> Self {
        let app_state = crate::zed::tests::init_test(cx);
        let visibility = Rc::new(TestVisibility::default());
        cx.update(|cx| {
            cx.set_global(AgentPanelInTests);
            crate::zed::init(cx);
            // Without it the test platform shows no toast.
            cx.set_app_identity("feathercode.test", "Feather");
            cx.set_global(acp_thread::StubSessionCounter(AtomicUsize::new(0)));
            start(Some(visibility.clone()), status_path, false, cx);
        });
        Self {
            app_state,
            visibility,
        }
    }

    async fn open(&self, path: &str, cx: &mut TestAppContext) -> WindowHandle<MultiWorkspace> {
        let paths = [PathBuf::from(path)];
        let window = cx
            .update(|cx| {
                workspace::open_paths(
                    &paths,
                    self.app_state.clone(),
                    OpenOptions {
                        workspace_matching: WorkspaceMatching::None,
                        open_mode: OpenMode::NewWindow,
                        ..OpenOptions::default()
                    },
                    cx,
                )
            })
            .await
            .unwrap()
            .window;
        cx.run_until_parked();
        window
    }

    async fn open_new(&self, path: &str, cx: &mut TestAppContext) -> TestProject {
        self.app_state
            .fs
            .as_fake()
            .insert_tree(path, json!({ "a.txt": "" }))
            .await;
        let window = self.open(path, cx).await;
        let panel = window
            .read_with(cx, |multi_workspace, cx| {
                multi_workspace.panel::<AgentPanel>(cx)
            })
            .unwrap()
            .expect("a project has an agent panel");
        TestProject { window, panel }
    }

    /// The project of a session that the user did not open, held by the window of `shown`.
    async fn load_in_background(
        &self,
        shown: &TestProject,
        path: &str,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, TestProject) {
        self.app_state
            .fs
            .as_fake()
            .insert_tree(path, json!({ "a.txt": "" }))
            .await;
        let window = shown.window;
        let workspace = cx
            .update(|cx| {
                Workspace::new_local(
                    vec![PathBuf::from(path)],
                    self.app_state.clone(),
                    Some(window),
                    None,
                    None,
                    OpenMode::Background,
                    cx,
                )
            })
            .await
            .unwrap()
            .workspace;
        cx.run_until_parked();
        let panel = workspace
            .read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
            .expect("a project has an agent panel");
        (workspace, TestProject { window, panel })
    }

    fn changes(&self) -> Vec<(Change, WindowHandle<MultiWorkspace>)> {
        self.visibility.0.borrow().clone()
    }
}

impl TestProject {
    fn send(&self, connection: &StubAgentConnection, cx: &mut TestAppContext) -> acp_v2::SessionId {
        let mut cx = VisualTestContext::from_window(self.window.into(), cx);
        open_thread_with_connection(&self.panel, connection.clone(), &mut cx);
        send_message(&self.panel, &mut cx);
        active_session_id(&self.panel, &cx)
    }

    /// A thread whose first turn is over.
    fn send_and_finish(&self, connection: &StubAgentConnection, cx: &mut TestAppContext) {
        let session_id = self.send(connection, cx);
        connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
        cx.run_until_parked();
    }

    /// Claude Code in a terminal, after its last report.
    fn open_agent_terminal(
        &self,
        state: Option<ReportedState>,
        cx: &mut TestAppContext,
    ) -> TerminalId {
        // As in the program, the window's own view is free while the panel changes.
        let terminal_id = cx
            .update_window(self.window.into(), |_, window, cx| {
                self.panel.update(cx, |panel, cx| {
                    panel.insert_test_agent_terminal("claude", "Fix it", window, cx)
                })
            })
            .unwrap()
            .unwrap();
        cx.run_until_parked();
        if let Some(state) = state {
            self.report(terminal_id, state, cx);
        }
        terminal_id
    }

    fn report(&self, terminal_id: TerminalId, state: ReportedState, cx: &mut TestAppContext) {
        cx.update_window(self.window.into(), |_, window, cx| {
            self.panel.update(cx, |panel, cx| {
                panel.report_test_agent(terminal_id, state, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn send_again(&self, cx: &mut TestAppContext) {
        let mut cx = VisualTestContext::from_window(self.window.into(), cx);
        send_message(&self.panel, &mut cx);
    }

    fn active_thread(&self, cx: &mut TestAppContext) -> SessionConversation {
        self.panel.read_with(cx, |panel, cx| {
            SessionConversation::Thread(panel.active_thread_id(cx).unwrap())
        })
    }

    /// As the agent of this terminal does.
    fn keep(
        &self,
        terminal_id: TerminalId,
        reason: &str,
        until: DateTime<Local>,
        cx: &mut TestAppContext,
    ) {
        let keeper = self
            .panel
            .update(cx, |panel, cx| panel.session_keeper(terminal_id, cx));
        cx.update(|cx| keeper.keep(reason.to_string(), until, cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn has_terminal(&self, terminal_id: TerminalId, cx: &mut TestAppContext) -> bool {
        self.panel
            .read_with(cx, |panel, _| panel.has_terminal(terminal_id))
    }

    fn project(&self, cx: &mut TestAppContext) -> Entity<Project> {
        self.window
            .read_with(cx, |multi_workspace, cx| {
                multi_workspace.workspace().read(cx).project().clone()
            })
            .unwrap()
    }

    /// `None` when the panel does not hold the session any more.
    fn jobs(&self, conversation: SessionConversation, cx: &mut TestAppContext) -> Option<usize> {
        self.panel.read_with(cx, |panel, cx| {
            panel
                .loaded_sessions(cx)
                .iter()
                .find(|session| session.conversation == conversation)
                .map(|session| session.jobs.len())
        })
    }

    /// As the tray does.
    async fn stop(&self, conversation: SessionConversation, cx: &mut TestAppContext) {
        let id = cx.update(|cx| cx.global::<BackgroundWindows>().session_ids[&conversation]);
        cx.spawn(async move |mut cx| handle_request(BackgroundRequest::Stop(id), &mut cx).await)
            .await;
        cx.run_until_parked();
    }

    /// The end of a turn after which these jobs wait.
    fn report_jobs(
        &self,
        terminal_id: TerminalId,
        jobs: Vec<ScheduledJob>,
        cx: &mut TestAppContext,
    ) {
        cx.update_window(self.window.into(), |_, window, cx| {
            self.panel.update(cx, |panel, cx| {
                panel.report_test_jobs(terminal_id, ReportedState::Done, Some(jobs), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// The usage limit has ended the turn.
    fn pause(&self, terminal_id: TerminalId, resets_in: TimeDelta, cx: &mut TestAppContext) {
        cx.update_window(self.window.into(), |_, window, cx| {
            self.panel.update(cx, |panel, cx| {
                let resets_at = agent_ui::time_of_jobs() + resets_in;
                panel.report_test_pause(terminal_id, resets_at, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn close(&self, cx: &mut TestAppContext) {
        self.window
            .update(cx, |multi_workspace, window, cx| {
                multi_workspace.close_window(&CloseWindow, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    /// Closes the project on the screen. The window stays.
    fn close_project(&self, cx: &mut TestAppContext) {
        cx.dispatch_action(self.window.into(), CloseProject);
        cx.run_until_parked();
    }

    /// As the open dialog does when the setting says that projects open in this window.
    fn open_in_this_window(&self, path: &str, cx: &mut TestAppContext) {
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.workspace.open_project_in = Some(OpenProjectIn::ThisWindow);
                });
            });
        });
        self.window
            .update(cx, |multi_workspace, window, cx| {
                multi_workspace
                    .open_project_from_ui(vec![PathBuf::from(path)], window, cx)
                    .detach_and_log_err(cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    /// The workspace on the screen.
    fn workspace(&self, cx: &mut TestAppContext) -> Entity<Workspace> {
        self.window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap()
    }

    fn holds(&self, workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> bool {
        self.window
            .read_with(cx, |multi_workspace, _| {
                multi_workspace.workspaces().any(|held| held == workspace)
            })
            .unwrap()
    }

    fn is_in_background(&self, workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> bool {
        self.window
            .read_with(cx, |multi_workspace, _| {
                multi_workspace.is_in_background(workspace)
            })
            .unwrap()
    }

    fn is_hidden(&self, cx: &mut TestAppContext) -> bool {
        cx.update(|cx| feather_hidden_windows::is_hidden(self.window.window_id(), cx))
    }

    fn is_open(&self, cx: &TestAppContext) -> bool {
        cx.windows().contains(&self.window.into())
    }

    fn starts_language_servers(&self, cx: &mut TestAppContext) -> bool {
        self.window
            .read_with(cx, |multi_workspace, cx| {
                let project = multi_workspace.workspace().read(cx).project().read(cx);
                project.lsp_store().read(cx).starts_language_servers()
            })
            .unwrap()
    }

    fn is_in_session(&self, cx: &mut TestAppContext) -> bool {
        self.window
            .read_with(cx, |multi_workspace, cx| {
                multi_workspace.workspace().read(cx).session_id().is_some()
            })
            .unwrap()
    }

    fn work(&self, cx: &mut TestAppContext) -> ThreadWork {
        self.panel.read_with(cx, |panel, cx| {
            panel.active_conversation_view().unwrap().read(cx).work(cx)
        })
    }
}

fn starts_language_servers(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        let project = workspace.project().read(cx);
        project.lsp_store().read(cx).starts_language_servers()
    })
}

/// Lets the watcher check as often as it does in this time.
fn wait(time: Duration, cx: &mut TestAppContext) {
    let mut waited = Duration::ZERO;
    while waited < time {
        cx.executor().advance_clock(CHECK_INTERVAL);
        cx.run_until_parked();
        waited += CHECK_INTERVAL;
    }
}

fn toast(text: &str, cx: &TestAppContext) -> Option<SystemNotification> {
    cx.delivered_system_notifications()
        .into_iter()
        .find(|toast| toast.title.contains(text) || toast.body.contains(text))
}

fn jobs_toasts(cx: &TestAppContext) -> Vec<SystemNotification> {
    cx.shown_system_notifications()
        .into_iter()
        .filter(|toast| toast.title == "Waits for its next scheduled run")
        .collect()
}

fn exit(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) {
    cx.dispatch_action(window.into(), Quit);
    cx.run_until_parked();
}

fn ended_processes(cx: &mut TestAppContext) -> Vec<u32> {
    cx.update(|cx| cx.global::<BackgroundWindows>().ended_processes.clone())
}

fn permission_request() -> StubAgentConnection {
    permission_request_after(Vec::new())
}

fn permission_request_after(mut updates: Vec<acp_v1::SessionUpdate>) -> StubAgentConnection {
    let connection = StubAgentConnection::new().with_permission_requests(HashMap::from_iter([(
        acp_v2::ToolCallId::new("1"),
        PermissionOptions::Flat(vec![acp_v2::PermissionOption::new(
            "1",
            "Allow",
            acp_v2::PermissionOptionKind::AllowOnce,
        )]),
    )]));
    updates.push(acp_v1::SessionUpdate::ToolCall(
        acp_v1::ToolCall::new(acp_v1::ToolCallId::new("1"), "Edit a file")
            .kind(acp_v1::ToolKind::Edit)
            .content(vec!["hi".into()]),
    ));
    connection.set_next_prompt_updates(updates);
    connection
}

#[gpui::test]
async fn test_a_window_hides_until_its_agent_is_done(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    let session_id = project.send(&connection, cx);

    project.close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(project.is_hidden(cx));
    assert_eq!(fixture.changes(), [(Change::Hidden, project.window)]);
    let closing = toast("1 agent is still working.", cx).unwrap();
    assert_eq!(closing.body, "Feather closes when it finishes.");
    assert!(!project.starts_language_servers(cx));
    // It is the last window, so the next start restores it.
    assert!(project.is_in_session(cx));

    // Closing it again changes nothing.
    project.close(cx);
    assert_eq!(fixture.changes().len(), 1);

    wait(Duration::from_secs(600), cx);
    assert!(project.is_open(cx));

    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(Duration::from_secs(50), cx);
    assert!(project.is_open(cx));
    wait(Duration::from_secs(20), cx);
    assert!(cx.windows().is_empty());
    assert!(toast("still working", cx).is_none());
}

#[gpui::test]
async fn test_a_window_without_a_working_agent_closes(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.send_and_finish(&StubAgentConnection::new(), cx);

    project.close(cx);
    assert!(cx.windows().is_empty());
    assert!(fixture.changes().is_empty());
    assert!(toast("working", cx).is_none());
}

#[gpui::test]
async fn test_a_queued_message_is_sent_after_the_window_was_closed(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    let session_id = project.send(&connection, cx);
    let delivery = project
        .window
        .update(cx, |_, window, cx| {
            project.panel.update(cx, |panel, cx| {
                panel.send_to_conversation(None, "And the tests".into(), window, cx)
            })
        })
        .unwrap();
    delivery.await.unwrap();

    project.close(cx);
    connection.end_turn(session_id.clone(), acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    assert_eq!(project.work(cx), ThreadWork::Working);
    wait(Duration::from_secs(120), cx);
    assert!(project.is_open(cx));

    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(Duration::from_secs(70), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_one_of_two_windows_hides(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let blog = fixture.open_new(path!("/blog"), cx).await;
    let connection = StubAgentConnection::new();
    let session_id = shop.send(&connection, cx);

    shop.close(cx);
    assert!(shop.is_hidden(cx));
    assert!(!blog.is_hidden(cx));
    assert_eq!(
        toast("1 agent is still working.", cx).unwrap().body,
        "Its project closes when it finishes."
    );
    assert_eq!(
        cx.update(|cx| feather_hidden_windows::visible_workspace_windows(cx)),
        [blog.window]
    );
    // The next start does not restore a window that was closed before the last one.
    assert!(!shop.is_in_session(cx));

    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(Duration::from_secs(70), cx);
    assert!(!shop.is_open(cx));
    assert!(blog.is_open(cx));
}

#[gpui::test]
async fn test_opening_the_project_shows_the_hidden_window(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let blog = fixture.open_new(path!("/blog"), cx).await;
    let connection = StubAgentConnection::new();
    shop.send(&connection, cx);
    shop.close(cx);
    assert!(!shop.starts_language_servers(cx));

    // From the command line, with a request for a new window.
    assert_eq!(fixture.open(path!("/shop"), cx).await, shop.window);
    assert!(!shop.is_hidden(cx));
    assert_eq!(cx.windows().len(), 2);
    assert_eq!(
        fixture.changes(),
        [(Change::Hidden, shop.window), (Change::Shown, shop.window)]
    );
    assert_eq!(shop.work(cx), ThreadWork::Working);
    assert!(shop.starts_language_servers(cx));
    assert!(shop.is_in_session(cx));
    assert!(toast("still working", cx).is_none());

    // From the list of projects, in another window.
    shop.close(cx);
    assert!(shop.is_hidden(cx));
    assert!(
        toast("still working", cx).is_none(),
        "only the first time says it"
    );
    blog.window
        .update(cx, |multi_workspace, window, cx| {
            multi_workspace.open_project(
                vec![PathBuf::from(path!("/shop"))],
                OpenMode::Activate,
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(!shop.is_hidden(cx));
    assert_eq!(cx.windows().len(), 2);

    // The watcher forgot the window.
    wait(Duration::from_secs(120), cx);
    assert!(shop.is_open(cx));
}

#[gpui::test]
async fn test_a_start_without_a_project_shows_the_window_that_was_closed_last(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx);
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let blog = fixture.open_new(path!("/blog"), cx).await;
    shop.send(&StubAgentConnection::new(), cx);
    blog.send(&StubAgentConnection::new(), cx);
    assert!(!cx.update(show_latest));

    shop.close(cx);
    blog.close(cx);
    assert!(toast("1 agent is still working.", cx).is_some());
    assert!(
        toast("2 agents", cx).is_none(),
        "only the first time says it"
    );
    let app_state = fixture.app_state.clone();
    cx.spawn(async move |mut cx| crate::restore_or_create_workspace(app_state, &mut cx).await)
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(shop.is_hidden(cx));
    assert!(!blog.is_hidden(cx));
    assert_eq!(cx.windows().len(), 2);
}

#[gpui::test]
async fn test_activating_a_hidden_window_shows_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let blog = fixture.open_new(path!("/blog"), cx).await;
    shop.send(&StubAgentConnection::new(), cx);
    shop.close(cx);
    for project in [&blog, &shop] {
        project
            .window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
    }
    assert!(!shop.is_hidden(cx));
}

#[gpui::test]
async fn test_the_choices_of_an_exit_with_a_working_agent(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    project.send(&connection, cx);

    exit(project.window, cx);
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is still working.");
    assert!(detail.contains("shop"), "{detail}");
    // A second try does not ask twice.
    exit(project.window, cx);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(project.is_open(cx) && !project.is_hidden(cx));
    assert!(connection.take_cancel_calls().is_empty());

    exit(project.window, cx);
    cx.simulate_prompt_answer("Finish in Background");
    cx.run_until_parked();
    assert!(project.is_hidden(cx));
    assert!(connection.take_cancel_calls().is_empty());

    // The question needs a window, so the hidden one comes back for it.
    cx.update(|cx| crate::zed::quit(&Quit, cx));
    cx.run_until_parked();
    assert!(!project.is_hidden(cx));
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(project.is_hidden(cx));

    cx.update(|cx| crate::zed::quit(&Quit, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Stop Agents and Exit");
    cx.run_until_parked();
    assert_eq!(connection.take_cancel_calls().len(), 1);
    assert_eq!(project.work(cx), ThreadWork::Idle);
}

#[gpui::test]
async fn test_an_exit_without_a_working_agent_does_not_ask(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.send_and_finish(&StubAgentConnection::new(), cx);
    exit(project.window, cx);
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn test_a_restart_asks_and_the_tray_does_not(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    project.send(&connection, cx);

    cx.update(workspace::reload);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(connection.take_cancel_calls().is_empty());

    cx.update(|cx| cx.global_mut::<BackgroundWindows>().running_work = vec!["cargo run".into()]);
    cx.spawn(async move |mut cx| handle_request(BackgroundRequest::ExitNow, &mut cx).await)
        .detach();
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(connection.take_cancel_calls().len(), 1);
}

#[gpui::test]
async fn test_commands_that_an_agent_left_keep_the_window(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    let session_id = project.send(&connection, cx);

    project.close(cx);
    assert!(project.is_hidden(cx));
    connection.set_running_commands(vec![RunningCommand {
        process_id: NO_PROCESS,
        name: "npm run dev".into(),
    }]);
    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(Duration::from_secs(3600), cx);
    assert!(project.is_open(cx));
    let shown = cx
        .shown_system_notifications()
        .into_iter()
        .filter(|toast| toast.body.contains("npm run dev"))
        .collect::<Vec<_>>();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].actions[0].label, "Stop");

    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: shown[0].tag.clone(),
        action_id: Some(shown[0].actions[0].id.clone()),
    });
    cx.run_until_parked();
    wait(Duration::from_secs(10), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_commands_that_ran_when_the_window_closed_are_not_named(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    project.send_and_finish(&connection, cx);
    connection.set_running_commands(vec![RunningCommand {
        process_id: NO_PROCESS,
        name: "npm run dev".into(),
    }]);

    project.close(cx);
    wait(Duration::from_secs(3600), cx);
    assert!(project.is_hidden(cx) && project.is_open(cx));
    assert!(
        cx.shown_system_notifications()
            .iter()
            .all(|toast| !toast.body.contains("npm run dev"))
    );
}

fn hourly_job() -> ScheduledJob {
    ScheduledJob {
        id: "1a2b3c4d".into(),
        schedule: "23 * * * *".into(),
        recurring: true,
        prompt: "Check the build".into(),
        runs_at: None,
        planned_at: None,
        after_limit: false,
    }
}

/// A tool call that plans `hourly_job`.
fn planning() -> acp_v1::SessionUpdate {
    serde_json::from_value(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "create",
        "title": "CronCreate",
        "status": "completed",
        "rawInput": { "cron": "23 * * * *", "prompt": "Check the build" },
        "_meta": { "claudeCode": {
            "toolName": "CronCreate",
            "toolResponse": { "id": "1a2b3c4d", "recurring": true },
        } },
    }))
    .unwrap()
}

#[gpui::test]
async fn test_ending_a_chat_spares_the_commands_of_another(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    connection.set_running_commands(vec![RunningCommand {
        process_id: NO_PROCESS,
        name: "cargo build".into(),
    }]);
    let threads = [(); 2].map(|_| {
        project.send(&connection, cx);
        project.active_thread(cx)
    });
    project.close(cx);
    assert!(project.is_hidden(cx));

    project.stop(threads[0], cx).await;
    assert!(ended_processes(cx).is_empty());
    assert_eq!(connection.take_cancel_calls().len(), 1);
    project.stop(threads[1], cx).await;
    assert_eq!(ended_processes(cx), [NO_PROCESS]);
}

#[gpui::test]
async fn test_stop_during_a_turn_ends_the_jobs_too(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    connection.set_next_prompt_updates(vec![planning()]);
    project.send(&connection, cx);
    let thread = project.active_thread(cx);
    assert_eq!(project.jobs(thread, cx), Some(1));
    // The turn with the prepared updates ended with them.
    project.send_again(cx);
    assert_eq!(project.work(cx), ThreadWork::Working);

    project.close(cx);
    project.stop(thread, cx).await;
    assert_eq!(project.jobs(thread, cx), None);
    wait(Duration::from_secs(10), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_giving_up_ends_the_jobs_too(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = permission_request_after(vec![planning()]);
    project.send(&connection, cx);
    let thread = project.active_thread(cx);
    assert_eq!(project.work(cx), ThreadWork::WaitingForAnswer);
    assert_eq!(project.jobs(thread, cx), Some(1));
    // It keeps the window open.
    project.open_agent_terminal(Some(ReportedState::Working), cx);

    project.close(cx);
    wait(Duration::from_secs(31 * 60), cx);
    assert!(project.is_open(cx));
    assert_eq!(project.jobs(thread, cx), None);
}

fn set_unknown_jobs_on_close(value: UnknownJobsOnClose, cx: &mut TestAppContext) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.agent.get_or_insert_default().unknown_jobs_on_close = Some(value);
            });
        });
    });
}

#[gpui::test]
async fn test_the_setting_decides_about_jobs_that_are_not_known(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        project.panel.update(cx, |panel, cx| {
            panel.report_test_jobs(terminal_id, ReportedState::Ready, None, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    project.close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(project.is_hidden(cx));
    assert_eq!(
        toast("1 agent may have scheduled jobs.", cx).unwrap().body,
        "Feather stays until you stop it."
    );

    assert!(cx.update(show_latest));
    cx.run_until_parked();
    cx.update(|cx| {
        cx.global_mut::<BackgroundWindows>()
            .keeps_unknown_jobs
            .clear()
    });
    set_unknown_jobs_on_close(UnknownJobsOnClose::End, cx);
    project.close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_an_exit_does_not_wait_for_jobs_that_are_not_known(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        project.panel.update(cx, |panel, cx| {
            panel.report_test_jobs(terminal_id, ReportedState::Ready, None, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    exit(project.window, cx);
    assert!(!cx.has_pending_prompt());
    assert!(
        !project.is_hidden(cx),
        "it exits, and does not go on hidden"
    );
}

#[gpui::test]
async fn test_an_exit_ends_a_session_that_only_went_on_for_unknown_jobs(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        project.panel.update(cx, |panel, cx| {
            panel.report_test_jobs(terminal_id, ReportedState::Ready, None, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    project.close(cx);
    assert!(project.is_hidden(cx));

    cx.update(|cx| crate::zed::quit(&Quit, cx));
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(project.is_hidden(cx), "no window comes back for a question");
}

#[gpui::test]
async fn test_a_window_asks_about_jobs_that_are_not_known(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    set_unknown_jobs_on_close(UnknownJobsOnClose::Ask, cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    let report = |jobs, cx: &mut TestAppContext| {
        cx.update_window(project.window.into(), |_, window, cx| {
            project.panel.update(cx, |panel, cx| {
                panel.report_test_jobs(terminal_id, ReportedState::Ready, jobs, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    };
    report(None, cx);

    project.close(cx);
    let (question, _) = cx.pending_prompt().unwrap();
    assert!(question.ends_with("may have scheduled jobs."), "{question}");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(project.is_open(cx) && !project.is_hidden(cx));

    exit(project.window, cx);
    let (question, detail) = cx.pending_prompt().unwrap();
    assert_eq!(question, "1 agent may have scheduled jobs.");
    assert!(detail.contains("It may have scheduled jobs."), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    project.close(cx);
    cx.simulate_prompt_answer("Keep Running in Background");
    cx.run_until_parked();
    assert!(project.is_hidden(cx));
    wait(Duration::from_secs(3600), cx);
    assert!(project.is_open(cx));

    // The end of its next turn says that there are none.
    report(Some(Vec::new()), cx);
    wait(Duration::from_secs(70), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_a_session_with_unknown_jobs_can_end_with_the_window(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    set_unknown_jobs_on_close(UnknownJobsOnClose::Ask, cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        project.panel.update(cx, |panel, cx| {
            panel.report_test_jobs(terminal_id, ReportedState::Ready, None, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    project.close(cx);
    cx.simulate_prompt_answer("End and Close");
    cx.run_until_parked();
    assert!(!project.is_open(cx));
    assert!(fixture.changes().is_empty());
}

#[gpui::test]
async fn test_an_agent_that_waits_for_a_job_keeps_the_window(cx: &mut TestAppContext) {
    let path = std::env::temp_dir().join(format!(
        "feather-background-agents-{}.json",
        uuid::Uuid::new_v4()
    ));
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    project.report_jobs(terminal_id, vec![hourly_job()], cx);

    project.close(cx);
    assert!(project.is_hidden(cx));
    let closing = toast("1 agent waits for its next scheduled run.", cx).unwrap();
    assert_eq!(closing.body, "Feather stays until you stop it.");
    let status = feather_background::read_status(&path).unwrap().unwrap();
    assert_eq!(
        status.agents[0].state,
        BackgroundAgentState::CommandsLeft {
            commands: Vec::new(),
            jobs: vec!["Check the build, every hour at :23".into()],
            kept: Vec::new(),
        }
    );

    wait(Duration::from_secs(3600), cx);
    assert!(project.is_open(cx));
    // It waited already when the window closed.
    assert!(jobs_toasts(cx).is_empty());
    feather_background::remove_status(&path).unwrap();
}

#[gpui::test]
async fn test_a_job_that_an_agent_leaves_without_a_window_is_named(cx: &mut TestAppContext) {
    let path = std::env::temp_dir().join(format!(
        "feather-background-agents-{}.json",
        uuid::Uuid::new_v4()
    ));
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);

    project.close(cx);
    project.report_jobs(terminal_id, vec![hourly_job()], cx);
    wait(Duration::from_secs(3600), cx);
    assert!(project.is_open(cx));
    let shown = jobs_toasts(cx);
    assert_eq!(shown.len(), 1);
    assert_eq!(
        shown[0].body,
        "Check the build, every hour at :23. Feather stays until you stop it."
    );

    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: shown[0].tag.clone(),
        action_id: Some(shown[0].actions[0].id.clone()),
    });
    cx.run_until_parked();
    project
        .panel
        .read_with(cx, |panel, _| assert!(!panel.has_terminal(terminal_id)));
    wait(Duration::from_secs(10), cx);
    assert!(!project.is_open(cx));
    assert_eq!(feather_background::read_status(&path).unwrap(), None);
}

#[gpui::test]
async fn test_a_session_with_unknown_jobs_is_not_said_to_wait_for_one(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    // Before the other one, which makes the jobs of the conversation of the tests known.
    let unknown = project.open_agent_terminal(None, cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        project.panel.update(cx, |panel, cx| {
            panel.report_test_jobs(unknown, ReportedState::Ready, None, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let working = project.open_agent_terminal(Some(ReportedState::Working), cx);

    project.close(cx);
    assert_eq!(
        toast("1 agent is still working.", cx).unwrap().body,
        "Feather also stays for a session that may have scheduled jobs, until you stop it."
    );
    wait(Duration::from_secs(60), cx);
    project.report_jobs(working, vec![hourly_job()], cx);
    wait(Duration::from_secs(60), cx);
    let shown = jobs_toasts(cx);
    assert_eq!(shown.len(), 1);
    assert_eq!(
        shown[0].body,
        "Check the build, every hour at :23. Another session may have scheduled jobs. Feather \
         stays until you stop them."
    );
}

#[gpui::test]
async fn test_a_window_closes_when_no_job_waits_any_more(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    project.report_jobs(terminal_id, vec![hourly_job()], cx);
    project.close(cx);
    wait(Duration::from_secs(600), cx);
    assert!(project.is_open(cx));

    let past = ScheduledJob {
        recurring: false,
        runs_at: Some(agent_ui::time_of_jobs() - chrono::TimeDelta::hours(1)),
        ..hourly_job()
    };
    project.report_jobs(terminal_id, vec![past], cx);
    wait(Duration::from_secs(70), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_an_exit_says_that_jobs_go_on(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    project.report_jobs(terminal_id, vec![hourly_job()], cx);

    exit(project.window, cx);
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent waits for its next scheduled run.");
    assert!(
        detail.contains("Scheduled: Check the build, every hour at :23"),
        "{detail}"
    );
    assert!(
        detail.contains("goes on until you stop the scheduled jobs"),
        "{detail}"
    );
    cx.simulate_prompt_answer("Finish in Background");
    cx.run_until_parked();
    wait(Duration::from_secs(600), cx);
    assert!(project.is_hidden(cx));
}

#[test]
fn test_the_tray_knows_the_text_of_a_pause() {
    let pause = ScheduledJob::limit_reset(agent_ui::time_of_jobs());
    assert!(is_limit_pause(&job_text(&pause)));
    assert!(!is_limit_pause(&job_text(&hourly_job())));
}

#[gpui::test]
async fn test_a_pause_at_the_usage_limit_keeps_the_window(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.pause(terminal_id, TimeDelta::hours(2), cx);

    project.close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(project.is_hidden(cx));
    let closing = toast("1 agent is paused until its usage limit resets.", cx).unwrap();
    assert_eq!(closing.body, "Feather closes when it finishes.");
    let status = feather_background::read_status(&path).unwrap().unwrap();
    let BackgroundAgentState::CommandsLeft { jobs, .. } = &status.agents[0].state else {
        panic!("{status:?}");
    };
    assert!(jobs[0].starts_with("Goes on when the usage limit resets, "));

    wait(Duration::from_secs(3600), cx);
    assert!(project.has_terminal(terminal_id, cx));
    assert!(jobs_toasts(cx).is_empty());

    // It goes on, and ends as any other.
    project.report(terminal_id, ReportedState::Working, cx);
    wait(Duration::from_secs(600), cx);
    assert!(project.is_open(cx));
    project.report(terminal_id, ReportedState::Done, cx);
    wait(Duration::from_secs(70), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_a_limit_that_an_agent_reaches_without_a_window_is_told_once(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.close(cx);
    project.pause(terminal_id, TimeDelta::hours(2), cx);
    wait(Duration::from_secs(600), cx);
    assert!(project.has_terminal(terminal_id, cx));
    assert!(toast("Paused until the usage limit resets", cx).is_some());
    assert!(jobs_toasts(cx).is_empty());
}

/// A window that was closed in a pause, ten minutes later.
async fn closed_in_a_pause(cx: &mut TestAppContext) -> (TestProject, TerminalId) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.pause(terminal_id, TimeDelta::hours(2), cx);
    project.close(cx);
    wait(Duration::from_secs(600), cx);
    assert!(project.is_open(cx));
    (project, terminal_id)
}

#[gpui::test]
async fn test_a_window_closes_when_an_error_ends_a_pause(cx: &mut TestAppContext) {
    let (project, terminal_id) = closed_in_a_pause(cx).await;
    project.report(terminal_id, ReportedState::Failed, cx);
    wait(Duration::from_secs(70), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_a_window_closes_when_the_time_of_a_pause_has_passed(cx: &mut TestAppContext) {
    let (project, terminal_id) = closed_in_a_pause(cx).await;
    // A test cannot turn the clock of the computer.
    project.pause(terminal_id, TimeDelta::minutes(-16), cx);
    wait(Duration::from_secs(70), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_an_exit_asks_about_a_paused_agent_whose_jobs_are_not_known(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        project.panel.update(cx, |panel, cx| {
            panel.report_test_jobs(terminal_id, ReportedState::Ready, None, window, cx);
            let resets_at = agent_ui::time_of_jobs() + TimeDelta::hours(2);
            panel.report_test_pause(terminal_id, resets_at, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    exit(project.window, cx);
    let (message, _) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is paused until its usage limit resets.");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
}

#[gpui::test]
async fn test_an_exit_says_that_an_agent_is_paused(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.pause(terminal_id, TimeDelta::hours(2), cx);

    exit(project.window, cx);
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is paused until its usage limit resets.");
    assert!(
        detail.contains("\n    Goes on when the usage limit resets, "),
        "{detail}"
    );
    assert!(detail.contains("goes on after the reset"), "{detail}");
    assert!(!detail.to_lowercase().contains("scheduled"), "{detail}");
    cx.simulate_prompt_answer("Finish in Background");
    cx.run_until_parked();
    wait(Duration::from_secs(600), cx);
    assert!(project.is_hidden(cx));
}

#[gpui::test]
async fn test_paused_and_waiting_agents_are_not_said_to_work(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let paused = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.pause(paused, TimeDelta::hours(2), cx);
    let waiting = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.report_jobs(waiting, vec![hourly_job()], cx);
    let expected = "2 agents are paused at their usage limit or have scheduled jobs.";

    exit(project.window, cx);
    assert_eq!(cx.pending_prompt().unwrap().0, expected);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    project.close(cx);
    assert!(toast(expected, cx).is_some());
}

/// As `wait`, and the computer stays awake all the time.
fn wait_awake(time: Duration, cx: &mut TestAppContext) {
    let mut waited = Duration::ZERO;
    while waited < time {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        waited += Duration::from_secs(1);
        assert!(
            cx.active_idle_sleep_preventions() > 0,
            "asleep after {waited:?}"
        );
    }
}

#[gpui::test]
async fn test_the_computer_stays_awake_while_an_agent_works_or_is_paused(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Ready), cx);
    wait(Duration::from_secs(10), cx);
    assert_eq!(cx.active_idle_sleep_preventions(), 0);

    project.report(terminal_id, ReportedState::Working, cx);
    wait(Duration::from_secs(5), cx);
    wait_awake(Duration::from_secs(300), cx);
    project.pause(terminal_id, TimeDelta::hours(2), cx);
    wait_awake(Duration::from_secs(300), cx);
    // Also without the window, and from one state to the next.
    project.close(cx);
    wait_awake(Duration::from_secs(300), cx);
    project.report(terminal_id, ReportedState::Working, cx);
    wait_awake(Duration::from_secs(300), cx);

    // The user has to answer.
    project.report(terminal_id, ReportedState::Waiting, cx);
    wait(Duration::from_secs(80), cx);
    assert_eq!(cx.active_idle_sleep_preventions(), 0);
    project.report(terminal_id, ReportedState::Working, cx);
    wait(Duration::from_secs(5), cx);
    wait_awake(Duration::from_secs(60), cx);

    // Another job is no reason.
    project.report_jobs(terminal_id, vec![hourly_job()], cx);
    wait(Duration::from_secs(80), cx);
    assert!(project.is_open(cx));
    assert_eq!(cx.active_idle_sleep_preventions(), 0);

    let own_timer = ScheduledJob {
        recurring: false,
        runs_at: Some(agent_ui::time_of_jobs() + TimeDelta::hours(2)),
        after_limit: true,
        ..hourly_job()
    };
    project.report_jobs(terminal_id, vec![own_timer], cx);
    wait(Duration::from_secs(5), cx);
    wait_awake(Duration::from_secs(300), cx);
    feather_background::remove_status(&path).unwrap();
}

#[gpui::test]
async fn test_the_setting_lets_the_computer_sleep(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.open_agent_terminal(Some(ReportedState::Working), cx);
    wait(Duration::from_secs(5), cx);
    for (is_on, expected) in [(false, 0), (true, 1)] {
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.agent.get_or_insert_default().prevent_idle_sleep = Some(is_on);
                });
            });
        });
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), expected, "{is_on}");
    }
    feather_background::remove_status(&path).unwrap();
}

/// The switch of the user.
fn set_kept(conversation: SessionConversation, is_kept: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        SessionStore::global(cx).update(cx, |store, cx| {
            store.update_extras(conversation, |extras| extras.keeps_running = is_kept, cx);
        });
    });
    cx.run_until_parked();
}

fn in_an_hour() -> DateTime<Local> {
    Local::now() + TimeDelta::hours(1)
}

fn kept_toasts(cx: &TestAppContext) -> Vec<SystemNotification> {
    cx.shown_system_notifications()
        .into_iter()
        .filter(|toast| toast.title == "An agent keeps its session running")
        .collect()
}

#[gpui::test]
async fn test_a_session_that_the_user_keeps_goes_on_until_the_switch_is_off(
    cx: &mut TestAppContext,
) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Done), cx);
    let other = project.open_agent_terminal(Some(ReportedState::Done), cx);
    let conversation = SessionConversation::Terminal(terminal_id);
    assert_eq!(listed(&path, cx), (Vec::new(), Vec::new()));
    set_kept(conversation, true, cx);
    let id = session_id_of(conversation, cx);
    assert_eq!(listed(&path, cx), (Vec::new(), vec![id]));

    project.close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(project.is_hidden(cx));
    assert!(project.has_terminal(terminal_id, cx));
    assert!(!project.has_terminal(other, cx));
    assert!(toast("1 agent is kept running.", cx).is_some());
    let status = feather_background::read_status(&path).unwrap().unwrap();
    assert_eq!(
        status.agents[0].state,
        BackgroundAgentState::CommandsLeft {
            commands: Vec::new(),
            jobs: vec!["Kept running by you".into()],
            kept: vec!["Kept running by you".into()],
        }
    );
    wait(Duration::from_secs(3600), cx);
    assert!(project.is_open(cx));
    assert!(kept_toasts(cx).is_empty() && jobs_toasts(cx).is_empty());

    // From the list of sessions in another window.
    set_kept(conversation, false, cx);
    wait(Duration::from_secs(50), cx);
    assert!(project.is_open(cx));
    wait(Duration::from_secs(20), cx);
    assert!(!project.is_open(cx));
    assert_eq!(feather_background::read_status(&path).unwrap(), None);
}

#[gpui::test]
async fn test_a_kept_session_that_works_is_not_said_to_end_when_it_finishes(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    set_kept(SessionConversation::Terminal(terminal_id), true, cx);

    project.close(cx);
    assert!(project.is_hidden(cx));
    assert_eq!(
        toast("1 agent is still working.", cx).unwrap().body,
        "Feather stays for sessions that are kept running, as long as they are kept."
    );
}

#[gpui::test]
async fn test_stop_ends_a_kept_chat_and_leaves_the_switch_on(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.send_and_finish(&StubAgentConnection::new(), cx);
    let thread = project.active_thread(cx);
    set_kept(thread, true, cx);
    project.close(cx);
    assert!(project.is_hidden(cx));
    wait(Duration::from_secs(600), cx);
    assert!(project.is_open(cx));

    project.stop(thread, cx).await;
    assert_eq!(project.jobs(thread, cx), None);
    wait(Duration::from_secs(10), cx);
    assert!(!project.is_open(cx));
    cx.update(|cx| assert!(SessionStore::global(cx).read(cx).keeps_running(thread)));
}

#[gpui::test]
async fn test_an_agent_that_keeps_its_session_is_named_and_can_be_stopped(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let by_user = project.open_agent_terminal(Some(ReportedState::Done), cx);
    set_kept(SessionConversation::Terminal(by_user), true, cx);
    let by_agent = project.open_agent_terminal(Some(ReportedState::Working), cx);

    project.close(cx);
    project.keep(by_agent, "waits for the review", in_an_hour(), cx);
    project.report(by_agent, ReportedState::Done, cx);
    wait(Duration::from_secs(600), cx);
    assert!(project.is_open(cx));
    let shown = kept_toasts(cx);
    assert_eq!(shown.len(), 1);
    assert!(
        shown[0].body.ends_with(": waits for the review"),
        "{}",
        shown[0].body
    );

    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: shown[0].tag.clone(),
        action_id: Some(shown[0].actions[0].id.clone()),
    });
    cx.run_until_parked();
    assert!(!project.has_terminal(by_agent, cx));
    // The user has not been asked about the other one.
    assert!(project.has_terminal(by_user, cx));
    wait(Duration::from_secs(120), cx);
    assert!(project.is_open(cx));
}

/// Presses "Stop" in this notification.
fn press_stop(toast: &SystemNotification, cx: &mut TestAppContext) {
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: toast.tag.clone(),
        action_id: Some(toast.actions[0].id.clone()),
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn test_stop_ends_a_session_that_works_again_since_its_notification(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let blog = fixture.open_new(path!("/blog"), cx).await;
    let kept = shop.open_agent_terminal(Some(ReportedState::Working), cx);
    let with_job = blog.open_agent_terminal(Some(ReportedState::Working), cx);
    shop.close(cx);
    blog.close(cx);

    shop.keep(kept, "waits for the review", in_an_hour(), cx);
    shop.report(kept, ReportedState::Done, cx);
    blog.report_jobs(with_job, vec![hourly_job()], cx);
    wait(Duration::from_secs(30), cx);
    let (keep, job) = (kept_toasts(cx), jobs_toasts(cx));
    assert_eq!((keep.len(), job.len()), (1, 1));

    // The review is there, and the job runs.
    shop.report(kept, ReportedState::Working, cx);
    blog.report(with_job, ReportedState::Working, cx);
    press_stop(&keep[0], cx);
    assert!(!shop.has_terminal(kept, cx));
    press_stop(&job[0], cx);
    assert!(!blog.has_terminal(with_job, cx));
    wait(Duration::from_secs(10), cx);
    assert!(!shop.is_open(cx) && !blog.is_open(cx));
}

#[gpui::test]
async fn test_a_done_agent_ends_beside_a_kept_one_and_leaves_its_news(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let kept = project.open_agent_terminal(Some(ReportedState::Done), cx);
    set_kept(SessionConversation::Terminal(kept), true, cx);
    let working = project.open_agent_terminal(Some(ReportedState::Working), cx);
    // A chat can share its process with others.
    let connection = StubAgentConnection::new();
    let session_id = project.send(&connection, cx);
    let thread = project.active_thread(cx);
    project.close(cx);

    project.report(working, ReportedState::Done, cx);
    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(Duration::from_secs(50), cx);
    assert!(project.has_terminal(working, cx));
    wait(Duration::from_secs(20), cx);
    assert!(!project.has_terminal(working, cx));
    assert!(project.has_terminal(kept, cx));
    assert!(project.jobs(thread, cx).is_some());
    assert!(toast("Finished", cx).is_some());
    // The next start can continue it.
    let is_saved = cx.update(|cx| {
        agent_ui::terminal_thread_metadata_store::TerminalThreadMetadataStore::global(cx)
            .read(cx)
            .entry(working)
            .is_some()
    });
    assert!(is_saved);
    wait(Duration::from_secs(3600), cx);
    assert!(project.is_hidden(cx) && project.is_open(cx));
    feather_background::remove_status(&path).unwrap();
}

#[gpui::test]
async fn test_a_kept_chat_gets_its_process_back_when_the_window_closes(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let agent = agent_ui::test_support::FakeIdleAgent::new(true, true);
    {
        let cx = &mut VisualTestContext::from_window(project.window.into(), cx);
        open_thread_with_server(&project.panel, Rc::new(agent.clone()), cx);
        send_message(&project.panel, cx);
    }
    let thread = project.active_thread(cx);
    wait(Duration::from_secs(11 * 60), cx);
    assert_eq!((agent.started(), agent.ended()), (1, 1));

    agent.fail_starts(Some("the program is missing"));
    set_kept(thread, true, cx);
    assert_eq!(listed(&path, cx), (Vec::new(), Vec::new()));
    agent.fail_starts(None);
    project.close(cx);
    assert!(project.is_hidden(cx));
    assert_eq!(agent.started(), 2);
    wait(Duration::from_secs(3600), cx);
    assert!(project.is_open(cx));
    assert_eq!(agent.ended(), 1);
    assert_eq!(listed(&path, cx).0.len(), 1);
    feather_background::remove_status(&path).unwrap();
}

#[gpui::test]
async fn test_a_kept_chat_whose_agent_does_not_start_ends_with_the_window(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let agent = agent_ui::test_support::FakeIdleAgent::new(true, true);
    {
        let cx = &mut VisualTestContext::from_window(project.window.into(), cx);
        open_thread_with_server(&project.panel, Rc::new(agent.clone()), cx);
        send_message(&project.panel, cx);
    }
    let thread = project.active_thread(cx);
    wait(Duration::from_secs(11 * 60), cx);
    agent.fail_starts(Some("the program is missing"));
    set_kept(thread, true, cx);
    assert!(toast("did not start again", cx).is_none());
    project.close(cx);
    assert!(!project.is_open(cx));
    assert!(fixture.changes().is_empty());
    let told = toast("did not start again", cx).unwrap();
    assert!(told.body.contains("does not go on without its window"));
}

#[gpui::test]
async fn test_codex_goes_on_before_its_first_prompt(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = cx
        .update_window(project.window.into(), |_, window, cx| {
            project.panel.update(cx, |panel, cx| {
                panel.insert_test_agent_terminal("codex", "Fix it", window, cx)
            })
        })
        .unwrap()
        .unwrap();
    set_kept(SessionConversation::Terminal(terminal_id), true, cx);
    assert_eq!(listed(&path, cx).1.len(), 1);

    exit(project.window, cx);
    let (message, _) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is kept running.");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    // It keeps the window.
    project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.close(cx);
    assert!(!cx.has_pending_prompt(), "it is no running command");
    assert!(project.is_hidden(cx));
    wait(Duration::from_secs(3600), cx);
    assert!(project.has_terminal(terminal_id, cx));

    // Nobody would see it any more beside the other one.
    set_kept(SessionConversation::Terminal(terminal_id), false, cx);
    wait(Duration::from_secs(70), cx);
    assert!(!project.has_terminal(terminal_id, cx));
    assert!(project.is_open(cx));
    feather_background::remove_status(&path).unwrap();
}

#[gpui::test]
async fn test_a_window_waits_for_the_saved_switch_before_it_closes(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Done), cx);
    set_kept(SessionConversation::Terminal(terminal_id), true, cx);
    cx.update(|cx| SessionStore::load_again_after(Duration::from_secs(1), cx));

    project.close(cx);
    assert!(project.is_open(cx) && !project.is_hidden(cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(project.is_hidden(cx));
}

#[gpui::test]
async fn test_the_switch_going_off_leaves_the_setting_about_unknown_jobs(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    set_unknown_jobs_on_close(UnknownJobsOnClose::KeepRunning, cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        project.panel.update(cx, |panel, cx| {
            panel.report_test_jobs(terminal_id, ReportedState::Ready, None, window, cx);
        });
    })
    .unwrap();
    let conversation = SessionConversation::Terminal(terminal_id);
    set_kept(conversation, true, cx);

    project.close(cx);
    assert!(project.is_hidden(cx));
    assert!(toast("1 agent is kept running.", cx).is_some());
    set_kept(conversation, false, cx);
    wait(Duration::from_secs(3600), cx);
    assert!(project.is_open(cx));
    assert!(project.has_terminal(terminal_id, cx));
}

#[gpui::test]
async fn test_a_window_closes_a_minute_after_the_keep_of_the_agent(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.keep(terminal_id, "waits for a message", in_an_hour(), cx);
    project.report(terminal_id, ReportedState::Done, cx);

    project.close(cx);
    assert!(project.is_hidden(cx));
    wait(Duration::from_secs(600), cx);
    assert!(project.is_open(cx));
    // The user was there when the agent said it.
    assert!(kept_toasts(cx).is_empty());

    // As if its time went by.
    let past = Local::now() - TimeDelta::minutes(1);
    project.keep(terminal_id, "waits for a message", past, cx);
    wait(Duration::from_secs(50), cx);
    assert!(project.is_open(cx));
    wait(Duration::from_secs(20), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_a_question_of_a_kept_session_waits_no_longer_than_others(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Waiting), cx);
    set_kept(SessionConversation::Terminal(terminal_id), true, cx);
    project.close(cx);
    wait(Duration::from_secs(29 * 60), cx);
    assert!(project.is_open(cx));
    wait(Duration::from_secs(2 * 60), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_a_kept_session_is_not_asked_about_for_unknown_jobs(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    set_unknown_jobs_on_close(UnknownJobsOnClose::Ask, cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(None, cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        project.panel.update(cx, |panel, cx| {
            panel.report_test_jobs(terminal_id, ReportedState::Ready, None, window, cx);
        });
    })
    .unwrap();
    set_kept(SessionConversation::Terminal(terminal_id), true, cx);

    project.close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(project.is_hidden(cx));
}

#[gpui::test]
async fn test_an_exit_says_that_a_kept_session_goes_on_after_its_work(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    set_kept(SessionConversation::Terminal(terminal_id), true, cx);

    exit(project.window, cx);
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is still working.");
    assert!(
        detail.contains("goes on for a session as long as it is kept"),
        "{detail}"
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
}

#[gpui::test]
async fn test_an_exit_says_once_that_jobs_and_kept_sessions_go_on(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let kept = project.open_agent_terminal(Some(ReportedState::Done), cx);
    set_kept(SessionConversation::Terminal(kept), true, cx);
    let with_job = project.open_agent_terminal(None, cx);
    project.report_jobs(with_job, vec![hourly_job()], cx);

    exit(project.window, cx);
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "2 agents are kept running or have scheduled jobs.");
    assert_eq!(detail.matches("In the background").count(), 1, "{detail}");
    assert!(
        detail.contains("until you stop the scheduled jobs, and as long as a session is kept."),
        "{detail}"
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
}

#[gpui::test]
async fn test_an_exit_says_who_keeps_a_session(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.keep(terminal_id, "waits for a message", in_an_hour(), cx);
    project.report(terminal_id, ReportedState::Done, cx);

    exit(project.window, cx);
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is kept running.");
    assert!(
        detail.contains("Kept running by Claude Code until ")
            && detail.contains(": waits for a message"),
        "{detail}"
    );
    cx.simulate_prompt_answer("Finish in Background");
    cx.run_until_parked();
    wait(Duration::from_secs(600), cx);
    assert!(project.is_hidden(cx));

    // A restart can only stop it.
    cx.update(workspace::reload);
    cx.run_until_parked();
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is kept running.");
    assert!(
        detail.contains("does not go on while Feather is closed"),
        "{detail}"
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(project.has_terminal(terminal_id, cx));
}

#[gpui::test]
async fn test_the_tools_of_an_agent_get_the_language_servers_of_a_closed_window(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx);
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let blog = fixture.open_new(path!("/blog"), cx).await;
    for project in [&shop, &blog] {
        project.open_agent_terminal(Some(ReportedState::Working), cx);
    }
    let stopped = blog.project(cx);
    stopped.update(cx, |project, cx| {
        let language_servers = project.lsp_store();
        language_servers.update(cx, |servers, cx| servers.stop_all_language_servers(cx));
    });
    let servers = cx.update(|cx| *cx.global::<ClosedWindowServers>());
    let project = shop.project(cx);
    let wake = |project: &Entity<Project>, cx: &mut TestAppContext| {
        cx.update(|cx| (servers.wake)(project, cx))
    };
    let sleep = |project: &Entity<Project>, cx: &mut TestAppContext| {
        cx.update(|cx| (servers.sleep)(project, cx));
    };

    // Those of an open window did not end with one.
    assert!(!wake(&project, cx));
    sleep(&project, cx);
    assert!(shop.starts_language_servers(cx));

    shop.close(cx);
    blog.close(cx);
    assert!(!shop.starts_language_servers(cx));
    assert!(wake(&project, cx));
    assert!(shop.starts_language_servers(cx));
    assert!(wake(&project, cx), "the next call finds them");
    sleep(&project, cx);
    assert!(!shop.starts_language_servers(cx));

    // Those that the user stopped stay stopped.
    assert!(!wake(&stopped, cx));
    assert!(!blog.starts_language_servers(cx));

    assert!(wake(&project, cx));
    cx.update(|cx| feather_hidden_windows::show(shop.window, cx));
    cx.run_until_parked();
    assert!(shop.starts_language_servers(cx));
    sleep(&project, cx);
    assert!(
        shop.starts_language_servers(cx),
        "the user sees the window again"
    );
}

#[gpui::test]
async fn test_a_question_that_nobody_answers_ends_the_agent(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = permission_request();
    project.send(&connection, cx);
    assert_eq!(project.work(cx), ThreadWork::WaitingForAnswer);

    project.close(cx);
    assert!(project.is_hidden(cx));
    let waiting = toast("Waiting for", cx).unwrap();

    // A click on the toast opens the window, and the agent still waits there.
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: waiting.tag,
        action_id: None,
    });
    cx.run_until_parked();
    assert!(!project.is_hidden(cx));
    assert_eq!(project.work(cx), ThreadWork::WaitingForAnswer);
    project.close(cx);

    wait(Duration::from_secs(29 * 60), cx);
    assert!(project.is_open(cx));
    assert!(connection.take_cancel_calls().is_empty());
    wait(Duration::from_secs(2 * 60), cx);
    assert!(!project.is_open(cx));
    assert!(toast("waited 30 minutes for an answer", cx).is_some());
}

#[gpui::test]
async fn test_an_agent_waits_without_a_limit_when_the_setting_is_zero(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings
                    .agent
                    .get_or_insert_default()
                    .background_answer_minutes = Some(0);
            });
        });
    });
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.send(&permission_request(), cx);
    project.close(cx);
    wait(Duration::from_secs(2 * 3600), cx);
    assert!(project.is_hidden(cx));
}

#[gpui::test]
async fn test_running_work_of_the_user_is_asked_about(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.send(&StubAgentConnection::new(), cx);
    cx.update(|cx| {
        cx.global_mut::<BackgroundWindows>().running_work = vec!["Server".into(), "claude".into()]
    });

    project.close(cx);
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "2 commands and sessions are still running.");
    assert!(detail.contains("Server") && detail.contains("claude"));
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(!project.is_hidden(cx));
    assert!(project.is_in_session(cx));

    project.close(cx);
    cx.simulate_prompt_answer("Close Anyway");
    cx.run_until_parked();
    assert!(project.is_hidden(cx));
}

#[gpui::test]
async fn test_the_tray_reads_the_agents_and_can_open_and_stop_them(cx: &mut TestAppContext) {
    let path = std::env::temp_dir().join(format!(
        "feather-background-agents-{}.json",
        uuid::Uuid::new_v4()
    ));
    let left_behind = BackgroundStatus {
        process_id: 1,
        ..BackgroundStatus::default()
    };
    feather_background::write_status(&path, &left_behind).unwrap();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    assert_eq!(feather_background::read_status(&path).unwrap(), None);

    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    project.send(&connection, cx);
    project.close(cx);
    let status = feather_background::read_status(&path).unwrap().unwrap();
    assert_eq!(status.process_id, std::process::id());
    assert_eq!(status.agents.len(), 1);
    assert_eq!(status.agents[0].project, "shop");
    assert_eq!(status.agents[0].state, BackgroundAgentState::Working);
    let id = status.agents[0].id;

    cx.spawn(async move |mut cx| handle_request(BackgroundRequest::Open(id), &mut cx).await)
        .await;
    cx.run_until_parked();
    assert!(!project.is_hidden(cx));
    let status = feather_background::read_status(&path).unwrap().unwrap();
    assert!(status.agents.is_empty());
    assert_eq!(status.open_agents.len(), 1);

    project.close(cx);
    cx.spawn(async move |mut cx| handle_request(BackgroundRequest::Stop(id), &mut cx).await)
        .await;
    assert_eq!(connection.take_cancel_calls().len(), 1);
    cx.run_until_parked();
    wait(Duration::from_secs(10), cx);
    assert!(!project.is_open(cx));
    assert_eq!(feather_background::read_status(&path).unwrap(), None);
}

/// A status file of its own.
fn status_file() -> PathBuf {
    std::env::temp_dir().join(format!(
        "feather-background-agents-{}.json",
        uuid::Uuid::new_v4()
    ))
}

/// The ids in the file, of closed windows and of open ones, after the changes were gathered.
fn listed(path: &std::path::Path, cx: &mut TestAppContext) -> (Vec<u64>, Vec<u64>) {
    cx.executor().advance_clock(STATUS_DELAY);
    cx.run_until_parked();
    let status = feather_background::read_status(path)
        .unwrap()
        .unwrap_or_default();
    let ids = |agents: Vec<BackgroundAgent>| agents.into_iter().map(|agent| agent.id).collect();
    (ids(status.agents), ids(status.open_agents))
}

fn session_id_of(conversation: SessionConversation, cx: &mut TestAppContext) -> u64 {
    cx.update(|cx| cx.global::<BackgroundWindows>().session_ids[&conversation])
}

#[gpui::test]
async fn test_the_tray_lists_the_sessions_of_open_and_of_closed_windows(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    let session_id = project.send(&connection, cx);
    let (closed, open) = listed(&path, cx);
    assert_eq!((closed.len(), open.len()), (0, 1));
    let id = open[0];
    assert_eq!(id, session_id_of(project.active_thread(cx), cx));

    project.close(cx);
    assert!(project.is_hidden(cx));
    assert_eq!(listed(&path, cx), (vec![id], Vec::new()));

    cx.spawn(async move |mut cx| handle_request(BackgroundRequest::Open(id), &mut cx).await)
        .await;
    cx.run_until_parked();
    assert!(!project.is_hidden(cx));
    assert_eq!(listed(&path, cx), (Vec::new(), vec![id]));

    // A session whose agent is done and left nothing is not listed.
    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    assert_eq!(listed(&path, cx), (Vec::new(), Vec::new()));
    assert!(!path.exists());
}

#[gpui::test]
async fn test_stopping_a_session_of_an_open_window_leaves_the_window(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    project.send(&connection, cx);
    let (_, open) = listed(&path, cx);
    let id = open[0];

    cx.spawn(async move |mut cx| handle_request(BackgroundRequest::Stop(id), &mut cx).await)
        .await;
    cx.run_until_parked();
    assert_eq!(connection.take_cancel_calls().len(), 1);
    assert_eq!(listed(&path, cx), (Vec::new(), Vec::new()));
    wait(Duration::from_secs(70), cx);
    assert!(project.is_open(cx));
    assert!(!project.is_hidden(cx));
    assert!(fixture.changes().is_empty());
}

#[gpui::test]
async fn test_a_command_left_in_an_open_window_is_listed_while_it_runs(cx: &mut TestAppContext) {
    let path = status_file();
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let connection = StubAgentConnection::new();
    let session_id = project.send(&connection, cx);
    connection.set_running_commands(vec![RunningCommand {
        process_id: NO_PROCESS,
        name: "npm run dev".into(),
    }]);
    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    assert_eq!(listed(&path, cx).1.len(), 1);
    let status = feather_background::read_status(&path).unwrap().unwrap();
    assert_eq!(
        status.open_agents[0].state,
        BackgroundAgentState::CommandsLeft {
            commands: vec!["npm run dev".into()],
            jobs: Vec::new(),
            kept: Vec::new(),
        }
    );

    // No event tells that it ended.
    connection.set_running_commands(Vec::new());
    wait(CHECK_INTERVAL * 2, cx);
    assert_eq!(listed(&path, cx), (Vec::new(), Vec::new()));
    cx.update(|cx| {
        assert!(cx.global::<BackgroundWindows>().command_watcher.is_none());
    });
}

#[gpui::test]
async fn test_a_status_that_could_not_be_written_is_written_again(cx: &mut TestAppContext) {
    let folder = status_file();
    let path = folder.join("background_agents.json");
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.send(&StubAgentConnection::new(), cx);
    assert_eq!(listed(&path, cx), (Vec::new(), Vec::new()));

    std::fs::create_dir(&folder).unwrap();
    wait(CHECK_INTERVAL, cx);
    assert_eq!(listed(&path, cx).1.len(), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[gpui::test]
async fn test_an_agent_in_a_terminal_works_on_without_its_window(cx: &mut TestAppContext) {
    let path = std::env::temp_dir().join(format!(
        "feather-background-agents-{}.json",
        uuid::Uuid::new_v4()
    ));
    let fixture = Fixture::with_status(Some(path.clone()), cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let done = project.open_agent_terminal(Some(ReportedState::Done), cx);
    let working = project.open_agent_terminal(Some(ReportedState::Working), cx);

    project.close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(project.is_hidden(cx));
    assert!(toast("1 agent is still working.", cx).is_some());
    let status = feather_background::read_status(&path).unwrap().unwrap();
    assert_eq!(status.agents.len(), 1);
    assert_eq!(status.agents[0].agent, "Claude Code");
    assert_eq!(status.agents[0].state, BackgroundAgentState::Working);
    project.panel.read_with(cx, |panel, _| {
        assert!(panel.has_terminal(working));
        assert!(!panel.has_terminal(done));
    });
    wait(Duration::from_secs(600), cx);
    assert!(project.is_open(cx));

    project.report(working, ReportedState::Done, cx);
    assert!(toast("Finished", cx).is_some());
    wait(Duration::from_secs(70), cx);
    assert!(!project.is_open(cx));
    // The user finds out later how it ended.
    assert!(toast("Finished", cx).is_some());
    assert_eq!(feather_background::read_status(&path).unwrap(), None);
}

#[gpui::test]
async fn test_an_agent_in_a_terminal_waits_for_the_same_time(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Waiting), cx);
    project.close(cx);
    assert!(project.is_hidden(cx));
    let waiting = toast("Waiting for your answer", cx).unwrap();

    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: waiting.tag,
        action_id: None,
    });
    cx.run_until_parked();
    assert!(!project.is_hidden(cx));
    project.panel.read_with(cx, |panel, _| {
        assert_eq!(panel.active_terminal_id(), Some(terminal_id));
    });

    project.close(cx);
    wait(Duration::from_secs(29 * 60), cx);
    assert!(project.is_open(cx));
    wait(Duration::from_secs(2 * 60), cx);
    assert!(!project.is_open(cx));
    assert!(toast("Claude Code waited 30 minutes for an answer", cx).is_some());
}

#[gpui::test]
async fn test_the_tray_can_stop_an_agent_in_a_terminal(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);
    project.close(cx);
    let id = cx.update(|cx| {
        cx.global::<BackgroundWindows>().session_ids[&SessionConversation::Terminal(terminal_id)]
    });
    cx.spawn(async move |mut cx| handle_request(BackgroundRequest::Stop(id), &mut cx).await)
        .await;
    cx.run_until_parked();
    project
        .panel
        .read_with(cx, |panel, _| assert!(!panel.has_terminal(terminal_id)));
    wait(Duration::from_secs(10), cx);
    assert!(!project.is_open(cx));
}

#[gpui::test]
async fn test_idle_and_silent_agents_in_terminals_end_with_the_window(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.open_agent_terminal(Some(ReportedState::Done), cx);
    project.open_agent_terminal(None, cx);
    // Only the silent one is named when the window asks about running commands.
    let asked = project
        .panel
        .read_with(cx, |panel, cx| panel.terminals_without_reports(cx).len());
    assert_eq!(asked, 1);
    project.close(cx);
    assert!(!project.is_open(cx));
    assert!(fixture.changes().is_empty());
}

#[gpui::test]
async fn test_a_window_hides_for_the_agent_of_a_project_in_the_background(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let (_api_workspace, api) = fixture.load_in_background(&shop, path!("/api"), cx).await;
    let connection = StubAgentConnection::new();
    let session_id = api.send(&connection, cx);

    shop.close(cx);
    assert!(shop.is_hidden(cx));
    assert!(toast("1 agent is still working.", cx).is_some());
    wait(Duration::from_secs(600), cx);
    assert!(shop.is_open(cx));

    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(Duration::from_secs(70), cx);
    assert!(!shop.is_open(cx));
}

#[gpui::test]
async fn test_showing_a_window_starts_no_language_server_of_a_project_in_the_background(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx);
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let (api_workspace, api) = fixture.load_in_background(&shop, path!("/api"), cx).await;
    api.send(&StubAgentConnection::new(), cx);
    shop.close(cx);
    assert!(!shop.starts_language_servers(cx));
    assert!(!starts_language_servers(&api_workspace, cx));

    assert!(cx.update(show_latest));
    cx.run_until_parked();
    let has_focus = shop
        .window
        .update(cx, |_, window, cx| window.focused(cx).is_some())
        .unwrap();
    assert!(has_focus, "the window reacts to the keyboard");
    assert!(shop.starts_language_servers(cx));
    assert!(!starts_language_servers(&api_workspace, cx));
    // The next start does not restore a project that the user never opened.
    api_workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.session_id(), None);
    });

    shop.window
        .update(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(api_workspace.clone(), None, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert!(starts_language_servers(&api_workspace, cx));
}

#[gpui::test]
async fn test_the_session_of_a_project_in_the_background_opens_as_a_tab_on_the_screen(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx);
    cx.update(|cx| {
        cx.set_global(workspace::SessionTabs {
            toggle_list: |_, _| {},
            focus_list: |_, _| {},
            step: |_, _, _| {},
        });
    });
    let shop = fixture.open_new(path!("/shop"), cx).await;
    let shop_workspace = shop
        .window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let (_api_workspace, api) = fixture.load_in_background(&shop, path!("/api"), cx).await;
    api.send(&StubAgentConnection::new(), cx);
    shop.close(cx);
    let (conversation, id) = cx.update(|cx| {
        cx.global::<BackgroundWindows>()
            .session_ids
            .iter()
            .map(|(conversation, id)| (*conversation, *id))
            .next()
            .expect("the session was seen when the window closed")
    });

    cx.spawn(async move |mut cx| handle_request(BackgroundRequest::Open(id), &mut cx).await)
        .await;
    cx.run_until_parked();
    assert!(!shop.is_hidden(cx));
    shop.window
        .read_with(cx, |multi_workspace, cx| {
            assert_eq!(multi_workspace.workspace(), &shop_workspace);
            let has_tab = shop_workspace
                .read(cx)
                .items_of_type::<agent_ui::AgentSessionTab>(cx)
                .any(|tab| tab.read(cx).session() == conversation);
            assert!(has_tab);
        })
        .unwrap();
}

#[gpui::test]
async fn test_side_windows_hide_and_come_back_with_their_window(cx: &mut TestAppContext) {
    use workspace::feather_side_windows::open_for_test;

    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let (side_window, _) = open_for_test(project.window, cx);
    let connection = StubAgentConnection::new();
    let session_id = project.send(&connection, cx);

    project.close(cx);
    assert!(project.is_hidden(cx));
    assert_eq!(
        fixture.changes(),
        [
            (Change::Hidden, project.window),
            (Change::Hidden, side_window)
        ]
    );
    assert!(cx.windows().contains(&side_window.into()));

    cx.update(|cx| assert!(show_latest(cx)));
    cx.run_until_parked();
    assert!(!project.is_hidden(cx));
    assert_eq!(
        fixture.changes()[2..],
        [
            (Change::Shown, side_window),
            (Change::Shown, project.window)
        ]
    );

    project.close(cx);
    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(Duration::from_secs(70), cx);
    assert!(cx.windows().is_empty());
}

/// Long enough for a project in the background to close after its agent is done.
const CLOSING_TIME: Duration = Duration::from_secs(130);

fn chat() -> StubAgentConnection {
    StubAgentConnection::new().with_supports_load_session(true)
}

#[gpui::test]
async fn test_closing_a_project_asks_before_its_agent_ends(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let shop = project.workspace(cx);
    let connection = chat();
    let session_id = project.send(&connection, cx);

    project.close_project(cx);
    let (message, detail) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is still working.");
    assert!(detail.contains("shop"), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(project.workspace(cx), shop);
    assert!(!project.is_in_background(&shop, cx));

    project.close_project(cx);
    cx.simulate_prompt_answer("Finish in Background");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_ne!(project.workspace(cx), shop);
    assert!(project.is_in_background(&shop, cx));
    assert!(!project.is_hidden(cx));
    assert!(!starts_language_servers(&shop, cx));
    // The next start does not restore a project that the user closed.
    shop.read_with(cx, |workspace, _| assert_eq!(workspace.session_id(), None));

    wait(Duration::from_secs(600), cx);
    assert!(project.is_in_background(&shop, cx));
    assert!(connection.take_cancel_calls().is_empty());

    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(CLOSING_TIME, cx);
    assert!(!project.holds(&shop, cx));
}

#[gpui::test]
async fn test_the_agents_of_a_closed_project_stop_when_the_user_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let shop = project.workspace(cx);
    let connection = chat();
    project.send(&connection, cx);
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Waiting), cx);

    project.close_project(cx);
    let (message, _) = cx.pending_prompt().unwrap();
    assert_eq!(message, "2 agents are still working.");
    cx.simulate_prompt_answer("Stop Agents and Close");
    cx.run_until_parked();
    wait(STOP_TIMEOUT, cx);
    assert_eq!(connection.take_cancel_calls().len(), 1);
    assert!(!project.has_terminal(terminal_id, cx));
    assert!(!project.holds(&shop, cx));
    assert!(project.is_open(cx));
}

#[gpui::test]
async fn test_this_window_lets_an_agent_go_on_and_finds_it_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    fixture
        .app_state
        .fs
        .as_fake()
        .insert_tree(path!("/blog"), json!({ "b.txt": "" }))
        .await;
    let shop = project.workspace(cx);
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Working), cx);

    project.open_in_this_window(path!("/blog"), cx);
    assert!(cx.has_pending_prompt());
    assert_eq!(project.workspace(cx), shop);
    cx.simulate_prompt_answer("Finish in Background");
    cx.run_until_parked();
    let blog = project.workspace(cx);
    assert_eq!(
        blog.read_with(cx, |workspace, cx| workspace.root_paths(cx)),
        [Arc::from(std::path::Path::new(path!("/blog")))]
    );
    assert!(project.is_in_background(&shop, cx));
    assert!(project.has_terminal(terminal_id, cx));

    project.open_in_this_window(path!("/shop"), cx);
    assert!(
        !cx.has_pending_prompt(),
        "nothing works in the other project"
    );
    assert_eq!(project.workspace(cx), shop);
    assert!(!project.is_in_background(&shop, cx));
    assert!(project.has_terminal(terminal_id, cx));
    assert!(starts_language_servers(&shop, cx));
    assert!(!project.holds(&blog, cx));
}

#[gpui::test]
async fn test_a_kept_session_goes_on_without_a_question_when_its_project_closes(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let shop = project.workspace(cx);
    let terminal_id = project.open_agent_terminal(Some(ReportedState::Done), cx);
    let other = project.open_agent_terminal(Some(ReportedState::Done), cx);
    let conversation = SessionConversation::Terminal(terminal_id);
    set_kept(conversation, true, cx);

    project.close_project(cx);
    assert!(!cx.has_pending_prompt());
    assert!(project.is_in_background(&shop, cx));
    assert!(project.has_terminal(terminal_id, cx));
    assert!(!project.has_terminal(other, cx));
    wait(Duration::from_secs(600), cx);
    assert!(project.is_in_background(&shop, cx));

    set_kept(conversation, false, cx);
    wait(CLOSING_TIME, cx);
    assert!(!project.holds(&shop, cx));
}

#[gpui::test]
async fn test_a_project_without_a_working_agent_closes_without_a_question(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let shop = project.workspace(cx);
    project.send_and_finish(&chat(), cx);
    project.open_agent_terminal(Some(ReportedState::Done), cx);

    project.close_project(cx);
    assert!(!cx.has_pending_prompt());
    assert!(!project.holds(&shop, cx));
}

#[gpui::test]
async fn test_an_agent_does_not_go_on_in_a_folder_that_is_deleted(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    let shop = project.workspace(cx);
    project.open_agent_terminal(Some(ReportedState::Working), cx);
    let remove = |cx: &mut TestAppContext| {
        let removing = project
            .window
            .update(cx, |multi_workspace, window, cx| {
                multi_workspace.remove([shop.clone()], RemovalIntent::KeepProject, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        removing
    };

    let removing = remove(cx);
    cx.simulate_prompt_answer("Cancel");
    assert!(!removing.await.unwrap());
    assert!(project.holds(&shop, cx));

    let removing = remove(cx);
    cx.simulate_prompt_answer("Stop Agents and Close");
    assert!(removing.await.unwrap());
    assert!(!project.holds(&shop, cx));
}

#[gpui::test]
async fn test_an_agent_without_a_project_is_asked_about(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let project = fixture.open_new(path!("/shop"), cx).await;
    project.close_project(cx);
    let empty = project.workspace(cx);
    let panel = empty
        .read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
        .expect("a window without a project has an agent panel");
    let without_project = TestProject {
        window: project.window,
        panel,
    };
    without_project.send(&chat(), cx);

    project.open_in_this_window(path!("/shop"), cx);
    let (message, _) = cx.pending_prompt().unwrap();
    assert_eq!(message, "1 agent is still working.");
    cx.simulate_prompt_answer("Finish in Background");
    cx.run_until_parked();
    assert_ne!(project.workspace(cx), empty);
    assert!(project.is_in_background(&empty, cx));
}

#[gpui::test]
async fn test_a_project_in_the_background_does_not_stay_for_its_own_tab(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    cx.update(|cx| {
        cx.set_global(workspace::SessionTabs {
            toggle_list: |_, _| {},
            focus_list: |_, _| {},
            step: |_, _, _| {},
        });
    });
    let project = fixture.open_new(path!("/shop"), cx).await;
    let shop = project.workspace(cx);
    let connection = chat();
    let session_id = project.send(&connection, cx);
    let conversation = project.active_thread(cx);
    cx.update_window(project.window.into(), |_, window, cx| {
        let folders = PathList::new(&[PathBuf::from(path!("/shop"))]);
        let session_project = SessionProject {
            folders,
            remote: None,
        };
        agent_ui::open_session(conversation, session_project, true, window, cx)
            .detach_and_log_err(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let tabs = shop.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<agent_ui::AgentSessionTab>(cx)
            .count()
    });
    assert_eq!(tabs, 1);

    project.close_project(cx);
    cx.simulate_prompt_answer("Finish in Background");
    cx.run_until_parked();
    assert!(project.is_in_background(&shop, cx));
    connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
    cx.run_until_parked();
    wait(CLOSING_TIME, cx);
    assert!(!project.holds(&shop, cx));
}
