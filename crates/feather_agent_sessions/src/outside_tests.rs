//! Sessions that were not started in Feather, with made-up files of Claude Code.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use acp_thread::{AgentSessionInfo, StubAgentConnection};
use agent_client_protocol::v2::schema as acp;
use agent_ui::{
    Agent, AgentPanel, AgentSessionTab, RunsElsewhere, SessionConversation, SessionStore, ThreadId,
    ThreadWork,
    feather_outside_sessions::{ContinueAs, outside_thread_id},
    terminal_thread_metadata_store::TerminalThreadMetadataStore,
    test_support::StubAgentServer,
    thread_metadata_store::{ThreadMetadata, ThreadMetadataStore},
};
use chrono::{DateTime, TimeDelta, Utc};
use fs::{FakeFs, Fs, RemoveOptions};
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _, VisualTestContext, px};
use project::{AgentId, Project, WorktreePaths};
use serde_json::{Value, json};
use settings::SettingsStore;
use util::{path, path_list::PathList};
use workspace::{MultiWorkspace, Workspace};

use crate::{
    AgentSessionsPanel,
    model::{ProjectKey, Row, Status},
    outside_sessions::{ClaudeFolder, RECHECK},
    session_list::REFRESH_DELAY,
};

/// It is not in the home folder, as with `CLAUDE_CONFIG_DIR`.
const CLAUDE: &str = path!("/claude data");
const SHOP: &str = path!("/code/my shop");
const FIRST: &str = "00000000-0000-4000-8000-000000000001";
const SECOND: &str = "00000000-0000-4000-8000-000000000002";
const THIRD: &str = "00000000-0000-4000-8000-000000000003";
/// No system gives this id to a process.
const DEAD_PROCESS: u32 = 4_000_000_001;

struct TestWindow {
    panel: Entity<AgentSessionsPanel>,
    workspace: Entity<Workspace>,
    fs: Arc<FakeFs>,
}

/// A window with the project `SHOP`, whose agent sessions are shown.
async fn open_window(cx: &mut TestAppContext) -> (TestWindow, VisualTestContext) {
    agent_ui::test_support::init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(SHOP, json!({ "cart.txt": "" })).await;
    fs.insert_tree(CLAUDE, json!({ "projects": {}, "sessions": {} }))
        .await;
    cx.update(|cx| {
        <dyn Fs>::set_global(fs.clone(), cx);
        cx.set_global(ClaudeFolder(PathBuf::from(CLAUDE)));
        agent::ThreadStore::init_global(cx);
        ThreadMetadataStore::init_global(cx);
        SessionStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
        crate::init(cx);
        cx.observe_new(|workspace: &mut Workspace, window, cx| {
            let Some(window) = window else {
                return;
            };
            let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
            workspace.add_panel(panel, window, cx);
        })
        .detach();
    });
    cx.run_until_parked();
    let project = Project::test(fs.clone(), [Path::new(SHOP)], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let panel = workspace.update_in(&mut cx, |workspace, window, cx| {
        let panel = AgentSessionsPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        workspace.focus_panel::<AgentSessionsPanel>(window, cx);
        panel
    });
    let window = TestWindow {
        panel,
        workspace,
        fs,
    };
    settle(&mut cx);
    (window, cx)
}

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.executor().advance_clock(REFRESH_DELAY * 2);
    }
    cx.run_until_parked();
}

fn at(minutes: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_750_000_000 + minutes * 60, 0).unwrap()
}

fn message(kind: &str, text: &str, folder: &str, minutes: i64) -> Value {
    json!({
        "isSidechain": false,
        "cwd": folder,
        "gitBranch": "cart",
        "type": kind,
        "message": { "role": kind, "content": text },
        "timestamp": at(minutes).to_rfc3339(),
    })
}

fn transcript(prompt: &str, folder: &str, minutes: i64) -> String {
    format!(
        "{}\n{}\n",
        message("user", prompt, folder, minutes - 1),
        message("assistant", "Done.", folder, minutes)
    )
}

/// As Claude Code names it.
fn sessions_folder(folder: &str) -> PathBuf {
    let name = folder.replace(|character: char| !character.is_ascii_alphanumeric(), "-");
    Path::new(CLAUDE).join("projects").join(name)
}

fn file_of(folder: &str, id: &str) -> PathBuf {
    sessions_folder(folder).join(format!("{id}.jsonl"))
}

async fn save(
    window: &TestWindow,
    folder: &str,
    id: &str,
    prompt: &str,
    minutes: i64,
    cx: &mut VisualTestContext,
) {
    write(window, folder, id, transcript(prompt, folder, minutes)).await;
    settle(cx);
}

async fn write(window: &TestWindow, folder: &str, id: &str, content: String) {
    let path = file_of(folder, id);
    window.fs.create_dir(path.parent().unwrap()).await.unwrap();
    window.fs.insert_file(path, content.into_bytes()).await;
}

/// A file as each running Claude Code has one.
async fn say_running(
    window: &TestWindow,
    process_id: u32,
    id: &str,
    status: &str,
    cx: &mut VisualTestContext,
) {
    let kind = json!({ "kind": "interactive", "status": status });
    say_running_as(window, process_id, id, kind, cx).await;
}

async fn say_running_as(
    window: &TestWindow,
    process_id: u32,
    id: &str,
    mut content: Value,
    cx: &mut VisualTestContext,
) {
    content["pid"] = json!(process_id);
    content["sessionId"] = json!(id);
    content["startedAt"] = json!(Utc::now().timestamp_millis());
    let path = Path::new(CLAUDE)
        .join("sessions")
        .join(format!("{process_id}.json"));
    window
        .fs
        .insert_file(path, content.to_string().into_bytes())
        .await;
    settle(cx);
}

/// The titles in the rows, in their order.
fn titles(window: &TestWindow, cx: &mut VisualTestContext) -> Vec<String> {
    window.panel.read_with(cx, |panel, cx| {
        let list = panel.list.read(cx);
        panel
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Session { conversation, .. } => {
                    Some(list.session(*conversation)?.title.to_string())
                }
                _ => None,
            })
            .collect()
    })
}

fn outside(id: &str) -> SessionConversation {
    SessionConversation::Thread(outside_thread_id("claude-acp", id))
}

fn status(window: &TestWindow, id: &str, cx: &mut VisualTestContext) -> Status {
    window.panel.read_with(cx, |panel, cx| {
        panel.list.read(cx).session(outside(id)).unwrap().status()
    })
}

fn open(window: &TestWindow, id: &str, form: Option<ContinueAs>, cx: &mut VisualTestContext) {
    window.panel.update_in(cx, |panel, window, cx| {
        panel.open_conversation_as(outside(id), form, window, cx);
    });
    settle(cx);
}

fn tabs(window: &TestWindow, cx: &mut VisualTestContext) -> Vec<SessionConversation> {
    window.workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<AgentSessionTab>(cx)
            .map(|tab| tab.read(cx).session())
            .collect()
    })
}

fn thread(session_id: &str, minutes: i64) -> ThreadMetadata {
    let folders = PathList::new(&[Path::new(SHOP)]);
    ThreadMetadata {
        thread_id: ThreadId::new(),
        session_id: Some(acp::SessionId::new(session_id.to_string())),
        agent_id: AgentId::new("claude-acp"),
        title: Some("Started here".into()),
        title_override: None,
        updated_at: at(minutes),
        created_at: Some(at(minutes)),
        interacted_at: Some(at(minutes)),
        worktree_paths: WorktreePaths::from_folder_paths(&folders),
        remote_connection: None,
        archived: false,
    }
}

fn save_thread(thread: ThreadMetadata, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        ThreadMetadataStore::global(cx).update(cx, |store, cx| store.save(thread, cx));
    });
    settle(cx);
}

/// Claude Code as a chat, answered by the stub.
fn install_chat(window: &TestWindow, connection: StubAgentConnection, cx: &mut VisualTestContext) {
    install(window, "claude-acp", connection, cx);
}

fn install(
    window: &TestWindow,
    id: &'static str,
    connection: StubAgentConnection,
    cx: &mut VisualTestContext,
) {
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.agent_servers.get_or_insert_default().insert(
                    id.to_string(),
                    settings::CustomAgentServerSettings::Custom {
                        path: PathBuf::from("/usr/bin/made-up-agent"),
                        args: Vec::new(),
                        env: Default::default(),
                        default_mode: None,
                        default_config_options: Default::default(),
                        favorite_config_option_values: Default::default(),
                    },
                );
            });
        });
    });
    cx.run_until_parked();
    window.workspace.update(cx, |workspace, cx| {
        let panel = workspace.panel::<AgentPanel>(cx).unwrap();
        let connections = panel.read(cx).connection_store().clone();
        connections.update(cx, |connections, cx| {
            connections.request_connection(
                Agent::from(AgentId::new(id)),
                Rc::new(StubAgentServer::new(
                    connection.with_agent_id(AgentId::new(id)),
                )),
                cx,
            );
        });
    });
    settle(cx);
}

#[gpui::test]
async fn sessions_of_other_programs_stand_among_those_of_feather(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save_thread(thread("feather-session", 20), cx);
    save(&window, SHOP, FIRST, "Older", 10, cx).await;
    save(&window, SHOP, SECOND, "Newer", 30, cx).await;
    assert_eq!(titles(&window, cx), ["Newer", "Started here", "Older"]);

    // It goes on in its own program.
    save(&window, SHOP, FIRST, "Older", 40, cx).await;
    assert_eq!(titles(&window, cx), ["Older", "Newer", "Started here"]);
    window.panel.read_with(cx, |panel, cx| {
        let list = panel.list.read(cx);
        let session = list.session(outside(FIRST)).unwrap();
        assert_eq!(session.time, at(40));
        assert_eq!(session.work, ThreadWork::Idle);
        assert_eq!(session.elsewhere.branch.as_deref(), Some("cart"));
        assert_eq!(session.folders, PathList::new(&[Path::new(SHOP)]));
    });

    window
        .fs
        .remove_file(&file_of(SHOP, FIRST), RemoveOptions::default())
        .await
        .unwrap();
    settle(cx);
    assert_eq!(titles(&window, cx), ["Newer", "Started here"]);
}

#[gpui::test]
async fn a_session_that_feather_started_is_there_once(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    save_thread(thread(FIRST, 5), cx);
    assert_eq!(titles(&window, cx), ["Started here"]);

    // It was continued outside.
    save(&window, SHOP, FIRST, "Fix the cart", 50, cx).await;
    assert_eq!(titles(&window, cx), ["Started here"]);
    window.panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.list.read(cx).sessions[0].time, at(50));
    });
}

#[gpui::test]
async fn an_import_does_not_put_a_session_into_the_archive(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    let imported = ThreadMetadata {
        archived: true,
        created_at: None,
        interacted_at: None,
        ..thread(FIRST, 5)
    };
    save_thread(imported, cx);
    assert_eq!(titles(&window, cx), ["Fix the cart"]);

    // One that the user archived in Feather stays in the archive.
    save(&window, SHOP, SECOND, "Archived", 20, cx).await;
    let archived = ThreadMetadata {
        archived: true,
        ..thread(SECOND, 5)
    };
    save_thread(archived, cx);
    assert_eq!(titles(&window, cx), ["Fix the cart"]);
}

#[gpui::test]
async fn delete_hides_a_session_and_touches_no_file(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;

    let delete = |cx: &mut VisualTestContext| {
        window.panel.update_in(cx, |panel, window, cx| {
            panel.ask_to_delete(vec![outside(FIRST)], window, cx);
        });
    };
    delete(cx);
    let (question, detail) = cx.pending_prompt().unwrap();
    assert!(question.contains("from the list"), "{question}");
    assert!(detail.contains("no file is deleted"), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert_eq!(titles(&window, cx).len(), 1);

    delete(cx);
    cx.simulate_prompt_answer("Hide");
    settle(cx);
    assert!(titles(&window, cx).is_empty());
    // Also after its program wrote to it again.
    save(&window, SHOP, FIRST, "Fix the cart", 50, cx).await;
    assert!(titles(&window, cx).is_empty());
    assert!(window.fs.is_file(&file_of(SHOP, FIRST)).await);
}

#[gpui::test]
async fn pin_rename_unread_and_archive_work_without_an_entry_in_feather(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    let targets = vec![outside(FIRST)];

    window.panel.update_in(cx, |panel, window, cx| {
        panel.toggle_pinned(targets.clone(), cx);
        panel.toggle_unread(targets.clone(), cx);
        panel.start_rename(
            crate::session_panel::RenameTarget::Session(outside(FIRST)),
            window,
            cx,
        );
        let editor = panel.rename.as_ref().unwrap().editor.clone();
        editor.update(cx, |editor, cx| editor.set_text("My cart", window, cx));
        panel.finish_rename(true, window, cx);
    });
    settle(cx);
    assert_eq!(titles(&window, cx), ["My cart"]);
    assert_eq!(status(&window, FIRST, cx), Status::Done);
    window.panel.read_with(cx, |panel, cx| {
        let list = panel.list.read(cx);
        let extras = &list.session(outside(FIRST)).unwrap().extras;
        assert!(extras.pinned_at.is_some());
    });

    window.panel.update_in(cx, |panel, window, cx| {
        panel.toggle_archived(targets.clone(), window, cx);
    });
    settle(cx);
    assert!(titles(&window, cx).is_empty());
    window.panel.update_in(cx, |panel, window, cx| {
        panel.toggle_archived(targets.clone(), window, cx);
    });
    settle(cx);
    assert_eq!(titles(&window, cx), ["My cart"]);
    // None of this made it a session of Feather.
    cx.update(|_, cx| assert!(ThreadMetadataStore::global(cx).read(cx).is_empty()));
}

#[gpui::test]
async fn a_click_goes_on_as_a_chat_when_the_agent_is_installed(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    install_chat(
        &window,
        StubAgentConnection::new().with_supports_load_session(true),
        cx,
    );
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    open(&window, FIRST, None, cx);

    assert!(!cx.has_pending_prompt());
    assert_eq!(tabs(&window, cx), [outside(FIRST)]);
    let resumed = window.workspace.read_with(cx, |workspace, cx| {
        let panel = workspace.panel::<AgentPanel>(cx).unwrap().read(cx);
        panel
            .loaded_sessions(cx)
            .iter()
            .filter_map(|session| Some(session.thread()?.read(cx).session_id().0.to_string()))
            .collect::<Vec<_>>()
    });
    assert_eq!(resumed, [FIRST]);
    assert_eq!(titles(&window, cx), ["Fix the cart"]);

    // It is one of Feather now, and still nothing that Feather deletes.
    window.panel.update_in(cx, |panel, window, cx| {
        assert!(!panel.is_unopened(outside(FIRST), cx));
        panel.ask_to_delete(vec![outside(FIRST)], window, cx);
    });
    cx.simulate_prompt_answer("Hide");
    settle(cx);
    assert!(titles(&window, cx).is_empty());
    assert!(tabs(&window, cx).is_empty());
    assert!(window.fs.is_file(&file_of(SHOP, FIRST)).await);
}

#[gpui::test]
async fn without_the_chat_a_click_goes_on_in_a_terminal(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    open(&window, FIRST, None, cx);

    let saved = cx.update(|_, cx| {
        let store = TerminalThreadMetadataStore::global(cx);
        store.read(cx).entries().cloned().collect::<Vec<_>>()
    });
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].working_directory, Some(PathBuf::from(SHOP)));
    let agent = saved[0].agent.clone().unwrap();
    assert_eq!(
        (agent.id.as_ref(), agent.conversation.as_deref()),
        ("claude", Some(FIRST))
    );
    assert_eq!(
        tabs(&window, cx),
        [SessionConversation::Terminal(saved[0].terminal_id)]
    );
    assert_eq!(titles(&window, cx).len(), 1);
    cx.update(|_, cx| assert!(ThreadMetadataStore::global(cx).read(cx).is_empty()));
}

#[gpui::test]
async fn the_menu_offers_both_forms(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    let forms = |cx: &mut VisualTestContext| {
        window.panel.read_with(cx, |panel, cx| {
            let list = panel.list.read(cx);
            panel.forms_of(&list.sessions[0], cx)
        })
    };
    assert_eq!(forms(cx), [ContinueAs::Terminal]);
    install_chat(
        &window,
        StubAgentConnection::new().with_supports_load_session(true),
        cx,
    );
    assert_eq!(forms(cx), [ContinueAs::Chat, ContinueAs::Terminal]);

    open(&window, FIRST, Some(ContinueAs::Terminal), cx);
    assert!(matches!(
        tabs(&window, cx)[..],
        [SessionConversation::Terminal(_)]
    ));
    assert_eq!(forms(cx), [ContinueAs::Chat, ContinueAs::Terminal]);
}

#[gpui::test]
async fn a_session_that_runs_elsewhere_asks_first(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    install_chat(
        &window,
        StubAgentConnection::new().with_supports_load_session(true),
        cx,
    );
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    // The process of the test stands for the other program.
    let process_id = std::process::id();
    say_running(&window, process_id, FIRST, "busy", cx).await;
    assert_eq!(status(&window, FIRST, cx), Status::Working);
    say_running(&window, process_id, FIRST, "waiting", cx).await;
    assert_eq!(status(&window, FIRST, cx), Status::NeedsInput);
    say_running(&window, process_id, FIRST, "idle", cx).await;
    assert_eq!(status(&window, FIRST, cx), Status::Idle);

    open(&window, FIRST, None, cx);
    let (question, _) = cx.pending_prompt().unwrap();
    assert!(question.contains("another program"), "{question}");
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert!(tabs(&window, cx).is_empty());
    cx.update(|_, cx| assert!(ThreadMetadataStore::global(cx).read(cx).is_empty()));

    open(&window, FIRST, None, cx);
    cx.simulate_prompt_answer("Open Anyway");
    settle(cx);
    assert_eq!(tabs(&window, cx), [outside(FIRST)]);
}

#[gpui::test]
async fn a_session_that_claude_code_runs_in_the_background_opens_without_a_question(
    cx: &mut TestAppContext,
) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    // A chat would be a second writer.
    install_chat(
        &window,
        StubAgentConnection::new().with_supports_load_session(true),
        cx,
    );
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    let in_background = json!({ "kind": "bg", "jobId": "671f77ee", "status": "waiting" });
    say_running_as(&window, std::process::id(), FIRST, in_background, cx).await;
    assert_eq!(status(&window, FIRST, cx), Status::NeedsInput);

    open(&window, FIRST, None, cx);
    assert!(!cx.has_pending_prompt());
    assert!(matches!(
        tabs(&window, cx)[..],
        [SessionConversation::Terminal(_)]
    ));
    // The user can still choose the chat, and then learns what can happen.
    let again = json!({ "kind": "bg", "jobId": "0a1b2c3d", "status": "idle" });
    save(&window, SHOP, SECOND, "Write the tests", 20, cx).await;
    say_running_as(&window, std::process::id(), SECOND, again, cx).await;
    open(&window, SECOND, Some(ContinueAs::Chat), cx);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
}

#[gpui::test]
async fn a_tab_can_ask_whether_its_session_runs_elsewhere(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, THIRD, "In a terminal", 10, cx).await;
    open(&window, THIRD, None, cx);
    let terminal = tabs(&window, cx)[0];
    assert!(matches!(terminal, SessionConversation::Terminal(_)));
    let runs = async |conversation, id: &'static str, cx: &mut VisualTestContext| {
        let check = cx.update(|_, cx| {
            let check = cx.global::<RunsElsewhere>().0;
            check(conversation, id.into(), cx)
        });
        check.await
    };
    say_running(&window, std::process::id(), FIRST, "idle", cx).await;
    assert!(runs(terminal, FIRST, cx).await);
    assert!(runs(outside(FIRST), FIRST, cx).await);
    assert!(!runs(terminal, SECOND, cx).await);

    // A terminal joins it, and a chat would write to it as well.
    let in_background = json!({ "kind": "bg", "jobId": "671f77ee", "status": "idle" });
    say_running_as(&window, std::process::id(), FIRST, in_background, cx).await;
    assert!(!runs(terminal, FIRST, cx).await);
    assert!(runs(outside(FIRST), FIRST, cx).await);
}

#[gpui::test]
async fn what_a_dead_process_left_behind_does_not_count(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    say_running(&window, DEAD_PROCESS, FIRST, "busy", cx).await;
    // The id of the process went to this test since.
    let path = Path::new(CLAUDE)
        .join("sessions")
        .join(format!("{}.json", std::process::id()));
    let content = json!({
        "pid": std::process::id(),
        "sessionId": FIRST,
        "startedAt": (Utc::now() - TimeDelta::days(30)).timestamp_millis(),
        "status": "busy",
    });
    window
        .fs
        .insert_file(path, content.to_string().into_bytes())
        .await;
    cx.executor().advance_clock(RECHECK * 2);
    settle(cx);
    assert_eq!(status(&window, FIRST, cx), Status::Idle);
    open(&window, FIRST, None, cx);
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn two_folders_with_the_same_name_at_claude_code_are_told_apart(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let other = path!("/code/my-shop");
    assert_eq!(sessions_folder(SHOP), sessions_folder(other));
    save(&window, SHOP, FIRST, "In the shop", 10, cx).await;
    save(&window, other, SECOND, "In the other", 20, cx).await;
    assert_eq!(titles(&window, cx), ["In the shop"]);

    window.panel.update(cx, |panel, cx| {
        panel
            .list
            .update(cx, |list, cx| list.add_folder(PathBuf::from(other), cx));
    });
    settle(cx);
    window.panel.read_with(cx, |panel, cx| {
        let list = panel.list.read(cx);
        let project = |id| list.session(outside(id)).unwrap().project.clone();
        let key = |folder: &str| ProjectKey::new(PathList::new(&[Path::new(folder)]), None);
        assert_eq!(project(FIRST), key(SHOP));
        assert_eq!(project(SECOND), key(other));
    });
}

#[gpui::test]
async fn a_session_of_a_worktree_stands_under_its_project(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let worktree = path!("/code/shop cart");
    window.fs.insert_tree(worktree, json!({})).await;
    window
        .fs
        .insert_tree(
            Path::new(SHOP).join(".git"),
            json!({
                "HEAD": "ref: refs/heads/main\n",
                "worktrees": { "cart": { "gitdir": format!("{worktree}/.git\n") } },
            }),
        )
        .await;
    save(&window, worktree, FIRST, "In the worktree", 10, cx).await;
    // The list is shown again.
    for is_shown in [false, true] {
        window.panel.update_in(cx, |panel, window, cx| {
            workspace::dock::Panel::set_active(panel, is_shown, window, cx);
        });
        settle(cx);
    }
    window.panel.read_with(cx, |panel, cx| {
        let list = panel.list.read(cx);
        let session = list.session(outside(FIRST)).unwrap();
        assert_eq!(session.project.folders, PathList::new(&[Path::new(SHOP)]));
        assert_eq!(session.folders, PathList::new(&[Path::new(worktree)]));
    });
}

#[gpui::test]
async fn a_narrow_tool_window_wraps_its_toolbar(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    for width in (30..=120).rev().map(|step| (step * 5) as f32) {
        window.workspace.update_in(cx, |workspace, window, cx| {
            workspace.left_dock().update(cx, |dock, cx| {
                dock.resize_panel_sizes(Some(px(width)), None, window, cx);
            });
        });
        cx.run_until_parked();
        let toolbar = cx.debug_bounds("agent-sessions-toolbar").unwrap();
        for selector in ["ICON-FolderAdd", "ICON-MagnifyingGlass"] {
            let icon = cx.debug_bounds(selector).expect("the button");
            assert!(
                icon.right() <= toolbar.right() - px(3.),
                "{selector} is cut at {width}"
            );
        }
    }
}

#[gpui::test]
async fn a_narrow_tool_window_shows_each_counter_whole_or_not(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    // One session is done and not read; no other counts.
    window.panel.update(cx, |panel, cx| {
        panel.toggle_unread(vec![outside(FIRST)], cx);
    });
    settle(cx);
    let resize = |width: f32, cx: &mut VisualTestContext| {
        window.workspace.update_in(cx, |workspace, window, cx| {
            workspace.left_dock().update(cx, |dock, cx| {
                dock.resize_panel_sizes(Some(px(width)), None, window, cx);
            });
        });
        cx.run_until_parked();
    };
    resize(600., cx);
    let title = cx.debug_bounds("agent-sessions-title").unwrap().size.width;
    let done = cx
        .debug_bounds("agent-sessions-counter-2")
        .unwrap()
        .size
        .width;
    assert!(cx.debug_bounds("agent-sessions-counter-0").is_some());
    assert!(cx.debug_bounds("agent-sessions-counter-1").is_some());

    for width in (30..=120).rev().map(|step| (step * 5) as f32) {
        resize(width, cx);
        let row = cx.debug_bounds("agent-sessions-title-row").unwrap();
        let counter = cx
            .debug_bounds("agent-sessions-counter-2")
            .expect("the number");
        assert!((counter.size.width - done).abs() <= px(1.), "at {width}");
        assert!(counter.right() <= row.right() + px(1.), "cut at {width}");
        let zeros = ["agent-sessions-counter-0", "agent-sessions-counter-1"]
            .into_iter()
            .filter(|selector| cx.debug_bounds(selector).is_some())
            .count();
        if zeros > 0 {
            let shown = cx.debug_bounds("agent-sessions-title").unwrap();
            assert!(
                shown.size.width >= title - px(1.),
                "the name is cut at {width}"
            );
        }
    }
    assert!(cx.debug_bounds("agent-sessions-counter-0").is_none());
    assert!(cx.debug_bounds("agent-sessions-title").unwrap().size.width < title);
}

#[gpui::test]
async fn strange_files_show_nothing(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    write(&window, SHOP, FIRST, String::new()).await;
    write(&window, SHOP, SECOND, "{\"kind\":\"new format\"}\n".into()).await;
    write(&window, SHOP, "agent-0001", transcript("Subagent", SHOP, 5)).await;
    let cut = transcript("Cut", SHOP, 10);
    write(&window, SHOP, THIRD, format!("{cut}{}", &cut[..40])).await;
    settle(cx);
    assert_eq!(titles(&window, cx), ["Cut"]);
}

#[gpui::test]
async fn a_folder_with_two_thousand_sessions_shows_the_newest(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    window.fs.pause_events();
    for number in 0..2000 {
        let id = format!("00000000-0000-4000-8000-{number:012}");
        let content = transcript(&format!("Session {number}"), SHOP, number);
        write(&window, SHOP, &id, content).await;
    }
    window.fs.unpause_events_and_flush();
    settle(cx);
    assert_eq!(
        titles(&window, cx),
        [
            "Session 1999",
            "Session 1998",
            "Session 1997",
            "Session 1996",
            "Session 1995"
        ]
    );
    window.panel.read_with(cx, |panel, _| {
        assert!(matches!(
            panel.rows.last(),
            Some(Row::ShowMore { hidden: 1995, .. })
        ));
    });
}

#[gpui::test]
async fn nothing_is_read_while_the_list_is_hidden_or_switched_off(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let set_shown = |is_shown: bool, cx: &mut VisualTestContext| {
        window.panel.update_in(cx, |panel, window, cx| {
            workspace::dock::Panel::set_active(panel, is_shown, window, cx);
        });
        settle(cx);
    };
    let count = |cx: &mut VisualTestContext| {
        window
            .panel
            .read_with(cx, |panel, cx| panel.list.read(cx).sessions.len())
    };
    set_shown(false, cx);
    save(&window, SHOP, FIRST, "Fix the cart", 10, cx).await;
    cx.executor().advance_clock(RECHECK * 2);
    settle(cx);
    assert_eq!(count(cx), 0);
    set_shown(true, cx);
    assert_eq!(count(cx), 1);

    let set_on = |is_on: bool, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.agent.get_or_insert_default().show_outside_sessions = Some(is_on);
                });
            });
        });
        settle(cx);
    };
    set_on(false, cx);
    assert_eq!(count(cx), 0);
    set_on(true, cx);
    assert_eq!(count(cx), 1);
}

#[gpui::test]
async fn sessions_of_claude_print_are_listed_only_with_their_switch(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    save(&window, SHOP, FIRST, "Typed", 10, cx).await;
    // As `claude -p` marks its lines.
    let mut script = message("user", "Asked by a script", SHOP, 19);
    script["entrypoint"] = json!("sdk-cli");
    let mut answer = message("assistant", "Done.", SHOP, 20);
    answer["entrypoint"] = json!("sdk-cli");
    write(&window, SHOP, SECOND, format!("{script}\n{answer}\n")).await;
    settle(cx);
    assert_eq!(titles(&window, cx), ["Typed"]);

    let set = |shows: bool, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let agent = content.agent.get_or_insert_default();
                    agent.show_claude_print_sessions = Some(shows);
                });
            });
        });
        settle(cx);
    };
    set(true, cx);
    assert_eq!(titles(&window, cx), ["Asked by a script", "Typed"]);
    set(false, cx);
    assert_eq!(titles(&window, cx), ["Typed"]);

    // One that was opened goes on like the others, and stays when the switch is off again.
    set(true, cx);
    open(&window, SECOND, None, cx);
    assert_eq!(titles(&window, cx).len(), 2);
    set(false, cx);
    assert_eq!(titles(&window, cx).len(), 2);
}

#[gpui::test]
async fn an_agent_that_runs_is_asked_for_its_sessions(cx: &mut TestAppContext) {
    let (window, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let listed = |id: &'static str, folder: &str, minutes: i64| AgentSessionInfo {
        title: Some(format!("Listed {id}").into()),
        work_dirs: Some(PathList::new(&[Path::new(folder)])),
        updated_at: Some(at(minutes)),
        ..AgentSessionInfo::new(id)
    };
    let connection = StubAgentConnection::new()
        .with_supports_load_session(true)
        .with_listed_sessions(vec![
            listed("one", SHOP, 10),
            listed("elsewhere", path!("/not/listed"), 20),
            listed("two", SHOP, 30),
        ]);
    install(&window, "made-up-agent", connection, cx);
    assert_eq!(titles(&window, cx), ["Listed two", "Listed one"]);

    let conversation = SessionConversation::Thread(outside_thread_id("made-up-agent", "one"));
    window.panel.update_in(cx, |panel, window, cx| {
        panel.open_conversation(conversation, window, cx);
    });
    settle(cx);
    assert_eq!(tabs(&window, cx), [conversation]);
    assert_eq!(titles(&window, cx).len(), 2);
}
