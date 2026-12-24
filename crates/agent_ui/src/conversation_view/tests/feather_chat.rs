//! Feather: what the chat shows of an agent that starts badly, is not signed in or opens an old
//! session again.

use project::agent_server_store::{
    ExternalAgentEntry, ExternalAgentServer, ExternalAgentSource, ResolvedAgentServerCommand,
};

use super::*;

/// An agent that only has a name.
struct NamedAgent;

impl ExternalAgentServer for NamedAgent {
    fn get_command(
        &mut self,
        _extra_args: Vec<String>,
        _extra_env: HashMap<String, String>,
        _cx: &mut gpui::AsyncApp,
    ) -> Task<Result<ResolvedAgentServerCommand>> {
        Task::ready(Err(anyhow!("this agent has no program")))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct AgentWithoutProgram;

impl AgentServer for AgentWithoutProgram {
    fn logo(&self) -> ui::IconName {
        ui::IconName::AiOpenAi
    }

    fn agent_id(&self) -> AgentId {
        "claude-acp".into()
    }

    fn connect(
        &self,
        _delegate: AgentServerDelegate,
        _project: Entity<Project>,
        _cx: &mut App,
    ) -> Task<gpui::Result<Rc<dyn AgentConnection>>> {
        Task::ready(Err(anyhow!(
            "Internal error: {{\n  \"details\": \"The program was not found.\"\n}}"
        )))
    }

    fn into_any(self: Rc<Self>) -> Rc<dyn Any> {
        self
    }
}

#[gpui::test]
async fn an_agent_that_does_not_start_is_named_and_explains_itself(cx: &mut TestAppContext) {
    init_test(cx);
    let (conversation_view, cx) = setup_conversation_view(AgentWithoutProgram, cx).await;
    conversation_view.update(cx, |view, cx| {
        assert_eq!(view.title(cx), "Error Loading claude-acp");
        view.agent_server_store.update(cx, |store, _| {
            store.external_agents.insert(
                "claude-acp".into(),
                ExternalAgentEntry::new(
                    Box::new(NamedAgent),
                    ExternalAgentSource::Registry,
                    None,
                    Some("Claude Agent".into()),
                ),
            );
        });
        assert_eq!(view.title(cx), "Error Loading Claude Agent");
    });

    add_to_workspace_with_size(conversation_view.clone(), true, cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("load-error-details-text").is_none());
    conversation_view.update(cx, |view, cx| {
        view.shows_load_error_details = true;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("load-error-details-text").is_some());
}

fn auth_status(state: acp_v2::AuthState) -> Option<acp_v2::AuthStatusResponse> {
    Some(acp_v2::AuthStatusResponse::new(state))
}

/// Opens a chat of an agent that has not found out yet whether the user is signed in.
async fn open_chat_before_the_answer(
    connection: &mut AuthGatedAgentConnection,
    cx: &mut TestAppContext,
) -> (
    watch::Sender<Option<acp_v2::AuthStatusResponse>>,
    Entity<ConversationView>,
    VisualTestContext,
) {
    // The agent starts sessions without a sign-in, and refuses the messages.
    *connection.authenticated.lock() = true;
    let (reports, receiver) = watch::channel(None);
    connection.auth_status = Some(receiver);
    let (view, cx) = setup_conversation_view(StubAgentServer::new(connection.clone()), cx).await;
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(*connection.new_session_calls.lock(), 1);
    (reports, view, cx.clone())
}

fn asks_for_sign_in(view: &Entity<ConversationView>, cx: &VisualTestContext) -> bool {
    view.read_with(cx, |view, _| {
        !view.as_connected().expect("a chat").auth_state.is_ok()
    })
}

#[gpui::test]
async fn a_late_answer_that_nobody_is_signed_in_shows_the_hint(cx: &mut TestAppContext) {
    init_test(cx);
    let mut connection = AuthGatedAgentConnection::new();
    let (mut reports, view, mut cx) = open_chat_before_the_answer(&mut connection, cx).await;
    let cx = &mut cx;
    message_editor(&view, cx).update_in(cx, |editor, window, cx| {
        editor.set_text("keep my draft", window, cx);
    });
    cx.run_until_parked();
    assert!(!asks_for_sign_in(&view, cx));

    // The answer that the agent could not find out does not end the wait.
    for state in [
        acp_v2::AuthState::Unknown,
        acp_v2::AuthState::Unauthenticated,
    ] {
        reports.send(auth_status(state)).expect("the chat listens");
        cx.run_until_parked();
    }
    assert!(asks_for_sign_in(&view, cx));

    // The user signs in with the program of the agent.
    reports
        .send(auth_status(acp_v2::AuthState::Authenticated))
        .expect("the chat listens");
    cx.run_until_parked();
    assert!(!asks_for_sign_in(&view, cx));
    assert_eq!(
        *connection.new_session_calls.lock(),
        2,
        "an agent cannot load a session that never got a message"
    );
    assert_eq!(
        message_editor(&view, cx).read_with(cx, |editor, cx| editor.text(cx)),
        "keep my draft"
    );
}

#[gpui::test]
async fn a_late_answer_does_not_disturb_a_chat_in_use(cx: &mut TestAppContext) {
    init_test(cx);
    let mut connection = AuthGatedAgentConnection::new();
    let (mut reports, view, mut cx) = open_chat_before_the_answer(&mut connection, cx).await;
    let cx = &mut cx;
    let thread = active_thread(&view, cx).read_with(cx, |view, _| view.thread.clone());
    thread.update(cx, |thread, cx| {
        thread.push_user_content_block(None, "Hello".into(), cx);
    });

    reports
        .send(auth_status(acp_v2::AuthState::Unauthenticated))
        .expect("the chat listens");
    cx.run_until_parked();
    assert!(!asks_for_sign_in(&view, cx));
}

#[gpui::test]
async fn a_message_that_needs_a_sign_in_shows_the_hint(cx: &mut TestAppContext) {
    init_test(cx);
    let connection = StubAgentConnection::new().with_auth_methods(vec![acp_v2::AuthMethod::Agent(
        acp_v2::AuthMethodAgent::new("login", "Sign in"),
    )]);
    let respond = connection.defer_next_prompt_response();
    let (view, cx) = setup_conversation_view(StubAgentServer::new(connection), cx).await;
    add_to_workspace_with_size(view.clone(), true, cx);
    message_editor(&view, cx).update_in(cx, |editor, window, cx| {
        editor.set_text("Hello", window, cx);
    });
    active_thread(&view, cx).update_in(cx, |view, window, cx| view.send(window, cx));
    cx.run_until_parked();
    respond
        .send(Err(anyhow!(agent_client_protocol::Error::auth_required())))
        .expect("the chat waits for the answer");
    cx.run_until_parked();

    active_thread(&view, cx).read_with(cx, |view, _| {
        assert!(matches!(
            view.thread_error,
            Some(ThreadError::AuthenticationRequired(_))
        ));
    });
    let sign_in = cx
        .debug_bounds("authenticate-submission")
        .expect("a button to sign in");
    cx.simulate_click(sign_in.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(asks_for_sign_in(&view, cx));
}

#[gpui::test]
async fn a_restored_session_shows_differences_and_stops(cx: &mut TestAppContext) {
    init_test(cx);
    let (conversation_view, cx) =
        setup_conversation_view(StubAgentServer::default_response(), cx).await;
    add_to_workspace_with_size(conversation_view.clone(), true, cx);
    let conversation =
        active_thread(&conversation_view, cx).read_with(cx, |view, _| view.conversation.clone());
    let thread = conversation_view.update(cx, |view, cx| {
        create_test_acp_thread(
            None,
            "restored",
            Rc::new(StubAgentConnection::new()),
            view.project.clone(),
            cx,
        )
    });
    let text = |kind: &str, text: &str| json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } });
    for update in [
        text("user_message_chunk", "Create a file"),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "write",
            "title": "Write hello.txt",
            "kind": "edit",
            "status": "completed",
            "content": [{
                "type": "diff",
                "path": "/project/hello.txt",
                "oldText": null,
                "newText": "hi",
            }],
        }),
        text("user_message_chunk", "Go on"),
        text("user_message_chunk", "[Request interrupted by user]"),
    ] {
        let update = serde_json::from_value(update).expect("an update of a session");
        thread
            .update(cx, |thread, cx| thread.handle_session_update(update, cx))
            .expect("the update applies");
    }
    cx.run_until_parked();
    let diff = thread.read_with(cx, |thread, _| {
        assert_eq!(thread.entries().len(), 3);
        thread.entries()[1]
            .diffs()
            .next()
            .expect("the difference of the file")
            .clone()
    });

    let thread_view = conversation_view.update_in(cx, |view, window, cx| {
        conversation.update(cx, |conversation, cx| {
            conversation.register_thread(thread.clone(), cx);
        });
        view.new_thread_view(thread, conversation, false, None, window, cx)
    });
    let difference = |cx: &VisualTestContext| {
        thread_view.read_with(cx, |view, cx| {
            let editor = view
                .entry_view_state
                .read(cx)
                .entry(1)?
                .editor_for_diff(&diff)?;
            Some(editor.read(cx).text(cx))
        })
    };
    assert!(
        difference(cx).is_none(),
        "a long session must not build the editors that nobody sees"
    );

    draw_restored_thread(&thread_view, cx);
    cx.run_until_parked();
    assert_eq!(difference(cx).as_deref(), Some("hi"));
    draw_restored_thread(&thread_view, cx);
    assert!(cx.debug_bounds("stopped-after-2").is_some());
    assert!(cx.debug_bounds("stopped-after-1").is_none());
}
