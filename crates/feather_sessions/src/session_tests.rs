//! Tests of whole sessions, with real repositories and a made-up agent.

use std::{path::Path, time::Duration};

use agent_ui::{
    Agent, AgentPanel, AgentSessionTab, LineCounts, SessionConversation, SessionProject,
    SessionStore, TerminalId, terminal_thread_metadata_store::TerminalThreadMetadataStore,
    thread_metadata_store::ThreadMetadataStore,
};
use editor::SplittableEditor;
use feather_terminal_agents::{ReportedState, TerminalAgentOptions};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, Task, TestAppContext,
    VisualTestContext,
};
use project::Project;
use settings::{AgentSessionPresetContent, SettingsStore};
use tempfile::TempDir;
use util::command::new_command;
use workspace::{
    Item as _, MultiWorkspace, PathList, SessionTabs, Workspace,
    feather_hidden_windows::{self, HiddenWindowHooks},
};
use zed_actions::feather_sessions::NewSessionInWorktree;

use crate::{
    new_session::{last_choice, remember_choice, start_session_now},
    new_session_modal::NewSessionModal,
    outside_start::{OutsideSession, OutsideStart, PromptState, start_from_outside},
    presets::{StartChoice, apply_options, refused_message},
    session::{
        NewSession, ProjectInfo, SessionAgent, conversation_of, is_cancellation, load_project,
        open_session, start_session,
    },
    session_changes::{ReviewKind, Target, changed_repositories, count_changes, open_review},
    session_header::session_header,
    worktree::Cancellation,
};

fn git(folder: &Path, arguments: &[&str]) -> String {
    let output = smol::block_on(
        new_command("git")
            .current_dir(folder)
            .args([
                "-c",
                "user.name=Test User",
                "-c",
                "user.email=test@example.com",
            ])
            .args(arguments)
            .output(),
    )
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A folder with the project `app` in it.
fn project_folder(is_repository: bool) -> TempDir {
    let folder = tempfile::tempdir().unwrap();
    let app = folder.path().join("app");
    std::fs::create_dir(&app).unwrap();
    std::fs::write(app.join("a.txt"), "a\n").unwrap();
    if is_repository {
        git(&app, &["init", "--quiet", "--initial-branch=main"]);
        git(&app, &["add", "--all"]);
        git(&app, &["commit", "--quiet", "-m", "First"]);
    }
    folder
}

async fn open_project(
    root: &Path,
    cx: &mut TestAppContext,
) -> (Entity<MultiWorkspace>, Entity<Workspace>, VisualTestContext) {
    cx.executor().allow_parking();
    agent_ui::test_support::init_test(cx);
    cx.update(|cx| {
        agent::ThreadStore::init_global(cx);
        ThreadMetadataStore::init_global(cx);
        TerminalThreadMetadataStore::init_global(cx);
        SessionStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
        crate::init(cx);
        // The app adds the panels when it opens a window, which these tests do not do.
        cx.observe_new(|workspace: &mut Workspace, window, cx| {
            let Some(window) = window else {
                return;
            };
            let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
            workspace.add_panel(panel, window, cx);
        })
        .detach();
    });
    let fs = fs::RealFs::new(None, cx.executor());
    cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
    let project = Project::test(fs, [root], cx).await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let multi_workspace = window.root(cx).unwrap();
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let cx = VisualTestContext::from_window(window.into(), cx);
    (multi_workspace, workspace, cx)
}

/// The files are real, so the scan is not over when the executor has nothing left to run.
async fn wait_for_git(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    cx.run_until_parked();
}

fn request(agent: SessionAgent) -> NewSession {
    NewSession {
        task: "Fix the login bug".into(),
        title: None,
        agent,
        options: TerminalAgentOptions::default(),
        branch: "feather/fix-the-login-bug".into(),
        base: None,
        take_changes: false,
        copy_files: true,
        is_from_outside: false,
    }
}

async fn start(
    workspace: &Entity<Workspace>,
    request: NewSession,
    cancellation: Cancellation,
    cx: &mut VisualTestContext,
) -> anyhow::Result<()> {
    let project = workspace.update(cx, |workspace, cx| load_project(workspace, cx));
    let project = project.await?;
    let workspace = workspace.downgrade();
    let session = cx
        .update(|window, cx| start_session(workspace, project, request, cancellation, window, cx));
    session.await.map(|_| ())
}

#[gpui::test]
async fn test_a_session_opens_its_worktree_and_gives_the_task_to_the_agent(
    cx: &mut TestAppContext,
) {
    let folder = project_folder(true);
    let app = folder.path().join("app");
    let (multi_workspace, first_workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;

    start(
        &first_workspace,
        request(SessionAgent::Agent(Agent::Stub)),
        Cancellation::default(),
        cx,
    )
    .await
    .unwrap();
    cx.run_until_parked();

    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    assert_ne!(workspace, first_workspace);
    wait_for_git(&workspace, cx).await;
    let session = workspace
        .read_with(cx, |workspace, cx| open_session(workspace, cx))
        .unwrap_or_else(|| {
            let (roots, repositories) = workspace.read_with(cx, |workspace, cx| {
                let folders = workspace
                    .project()
                    .read(cx)
                    .repositories(cx)
                    .values()
                    .map(|repository| repository.read(cx).work_directory_abs_path.clone())
                    .collect::<Vec<_>>();
                (workspace.root_paths(cx), folders)
            });
            let worktrees = git(&app, &["worktree", "list"]);
            panic!(
                "no session for the project {roots:?} with the repositories {repositories:?}; Git has {worktrees}"
            );
        });
    assert_eq!(session.record.title, "Fix the login bug");
    assert_eq!(session.part.branch, "feather/fix-the-login-bug");
    assert_eq!(
        git(&session.part.worktree_path, &["branch", "--show-current"]),
        "feather/fix-the-login-bug"
    );
    assert_eq!(git(&app, &["branch", "--show-current"]), "main");

    let panel = workspace
        .read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
        .unwrap();
    let shown = panel.read_with(cx, |panel, cx| panel.active_thread_id(cx));
    assert_eq!(
        conversation_of(&session.record),
        shown.map(SessionConversation::Thread)
    );
    let first_message = panel.read_with(cx, |panel, cx| {
        let thread = panel.active_agent_thread(cx).unwrap();
        let thread = thread.read(cx);
        thread.entries()[0].to_markdown(cx)
    });
    assert!(first_message.contains("Fix the login bug"));
}

#[gpui::test]
async fn test_a_cancelled_session_leaves_nothing(cx: &mut TestAppContext) {
    let folder = project_folder(true);
    let app = folder.path().join("app");
    let (multi_workspace, workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;

    // The third look comes after the worktree is there and before it is opened.
    for steps in 1..=3 {
        let error = start(
            &workspace,
            request(SessionAgent::Agent(Agent::Stub)),
            Cancellation::after_steps(steps),
            cx,
        )
        .await
        .unwrap_err();
        assert!(is_cancellation(&error), "{error:#}");
        assert_eq!(git(&app, &["branch", "--format=%(refname:short)"]), "main");
        assert_eq!(
            git(&app, &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
        assert!(!folder.path().join("worktrees").exists());
    }
    multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(multi_workspace.workspaces().count(), 1);
    });
}

#[gpui::test]
async fn test_a_project_without_git_gets_a_session_without_a_worktree(cx: &mut TestAppContext) {
    let folder = project_folder(false);
    let (multi_workspace, workspace, mut cx) = open_project(&folder.path().join("app"), cx).await;
    let cx = &mut cx;

    let project = workspace.update(cx, |workspace, cx| load_project(workspace, cx));
    let ProjectInfo::WithoutWorktree(reason) = project.await.unwrap() else {
        panic!("a project without Git has no repositories");
    };
    assert!(reason.contains("does not use Git"));

    start(
        &workspace,
        request(SessionAgent::Terminal),
        Cancellation::default(),
        cx,
    )
    .await
    .unwrap();
    cx.run_until_parked();
    let panel = workspace
        .read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
        .unwrap();
    panel.read_with(cx, |panel, cx| {
        assert!(panel.active_terminal_id().is_some());
        assert_eq!(panel.terminals(cx).len(), 1);
    });
    multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(multi_workspace.workspaces().count(), 1);
    });
}

#[gpui::test]
async fn test_the_dialog_names_the_branch_after_the_task(cx: &mut TestAppContext) {
    let folder = project_folder(true);
    let (_, workspace, mut cx) = open_project(&folder.path().join("app"), cx).await;
    let cx = &mut cx;

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_handle(cx).focus(window, cx);
    });
    cx.dispatch_action(NewSessionInWorktree);
    let dialog = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<NewSessionModal>(cx)
        })
        .expect("the action opens the dialog");
    dialog
        .update(cx, |dialog, _| dialog.take_loading_task())
        .await;
    cx.simulate_input("Fix the login bug");
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.branch(cx), "feather/fix-the-login-bug");
    });

    // The user's own name stays when the task changes.
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_branch("team/login", window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(" today");
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.branch(cx), "team/login");
    });
}

/// The files and the programs are real, so the executor does not know when they are done.
fn wait_until(cx: &mut VisualTestContext, mut is_done: impl FnMut(&mut VisualTestContext) -> bool) {
    for _ in 0..500 {
        cx.run_until_parked();
        if is_done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
        // The header counts again after a pause.
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    panic!("waited too long");
}

fn agent_panel(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<AgentPanel> {
    workspace
        .read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
        .unwrap()
}

async fn start_now(
    workspace: &Entity<Workspace>,
    preset: Option<&str>,
    cx: &mut VisualTestContext,
) -> anyhow::Result<SessionConversation> {
    let workspace = workspace.clone();
    let preset = preset.map(|preset| preset.to_string().into());
    let session = cx.update(|window, cx| start_session_now(workspace, preset, window, cx));
    session.await
}

fn set_presets(presets: Vec<AgentSessionPresetContent>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.agent.get_or_insert_default().session_presets = Some(presets);
            });
        });
    });
}

fn use_stub_agent(cx: &mut VisualTestContext) {
    cx.update(|_, cx| remember_choice(StartChoice::Agent("stub".into()), cx));
}

#[gpui::test]
async fn test_a_session_starts_at_once_in_the_project_folder(cx: &mut TestAppContext) {
    let folder = project_folder(true);
    let app = folder.path().join("app");
    let (multi_workspace, workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    use_stub_agent(cx);

    let session = start_now(&workspace, None, cx).await.unwrap();
    cx.run_until_parked();
    let SessionConversation::Thread(thread_id) = session else {
        panic!("the stub runs in the chat");
    };
    let panel = agent_panel(&workspace, cx);
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.active_thread_id(cx), Some(thread_id));
        assert!(panel.active_thread_is_draft(cx), "nothing is sent");
    });
    let head = git(&app, &["rev-parse", "HEAD"]);
    cx.update(|_, cx| {
        let starts = SessionStore::global(cx)
            .read(cx)
            .extras(session)
            .start_commits;
        assert_eq!(
            starts
                .into_iter()
                .map(|(_, commit)| commit)
                .collect::<Vec<_>>(),
            [head]
        );
    });

    let again = start_now(&workspace, None, cx).await.unwrap();
    assert_eq!(again, session, "an unused session is used again");
    multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(multi_workspace.workspaces().count(), 1);
    });
}

#[gpui::test]
async fn test_a_choice_that_the_agent_does_not_offer_does_not_stop_the_session(
    cx: &mut TestAppContext,
) {
    let folder = project_folder(true);
    let (_, workspace, mut cx) = open_project(&folder.path().join("app"), cx).await;
    let cx = &mut cx;
    set_presets(
        vec![AgentSessionPresetContent {
            name: "Odd".into(),
            agent: "stub".into(),
            model: Some("no-such-model".into()),
            text: Some("Look first.".into()),
            ..AgentSessionPresetContent::default()
        }],
        cx,
    );

    let session = start_now(&workspace, Some("Odd"), cx).await.unwrap();
    cx.run_until_parked();
    let SessionConversation::Thread(thread_id) = session else {
        panic!("the preset is for the chat");
    };
    let panel = agent_panel(&workspace, cx);
    let view = panel.read_with(cx, |panel, cx| {
        assert_eq!(
            panel.editor_text(thread_id, cx).as_deref(),
            Some("Look first.")
        );
        assert!(panel.active_thread_is_draft(cx), "the text is not sent");
        panel.active_conversation_view().unwrap().clone()
    });

    let thread = panel.read_with(cx, |panel, cx| panel.active_agent_thread(cx).unwrap());
    let options = TerminalAgentOptions {
        model: Some("no-such-model".into()),
        ..TerminalAgentOptions::default()
    };
    let applying = cx.update(|window, cx| {
        let view = view.downgrade();
        window.spawn(cx, async move |cx| {
            apply_options(&view, &thread, &options, cx).await
        })
    });
    assert_eq!(
        refused_message(&applying.await),
        "The agent does not offer the model “no-such-model”. The session started without it."
    );
    assert_eq!(
        cx.update(|_, cx| last_choice(cx)),
        Some(StartChoice::Preset("Odd".into()))
    );

    let error = start_now(&workspace, Some("Gone"), cx).await.unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "There is no preset with the name “Gone”."
    );
    // The preset that was used last is gone, and New Session still finds an agent.
    set_presets(Vec::new(), cx);
    assert!(start_now(&workspace, None, cx).await.is_ok());
}

#[gpui::test]
async fn test_a_preset_starts_an_agent_in_a_terminal(cx: &mut TestAppContext) {
    let folder = project_folder(true);
    let (_, workspace, mut cx) = open_project(&folder.path().join("app"), cx).await;
    let cx = &mut cx;
    set_presets(
        vec![
            AgentSessionPresetContent {
                name: "Plan".into(),
                agent: "claude".into(),
                in_terminal: Some(true),
                mode: Some("plan".into()),
                ..AgentSessionPresetContent::default()
            },
            AgentSessionPresetContent {
                name: "Unknown".into(),
                agent: "no-such-agent".into(),
                in_terminal: Some(true),
                ..AgentSessionPresetContent::default()
            },
        ],
        cx,
    );

    let session = start_now(&workspace, Some("Plan"), cx).await.unwrap();
    let SessionConversation::Terminal(terminal_id) = session else {
        panic!("the preset is for a terminal");
    };
    let panel = agent_panel(&workspace, cx);
    // The agent is not installed for the test, and its terminal opens in any case.
    wait_until(cx, |cx| {
        panel.read_with(cx, |panel, _| panel.has_terminal(terminal_id))
    });

    let error = start_now(&workspace, Some("Unknown"), cx)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("does not know the agent “no-such-agent”"),
        "{error:#}"
    );
}

#[gpui::test]
async fn test_a_worktree_session_leaves_the_project_as_it_is(cx: &mut TestAppContext) {
    let folder = project_folder(true);
    let app = folder.path().join("app");
    let (multi_workspace, first_workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.set_global(SessionTabs {
            toggle_list: |_, _| {},
            focus_list: |_, _| {},
            step: |_, _, _| {},
        });
    });

    start(
        &first_workspace,
        request(SessionAgent::Agent(Agent::Stub)),
        Cancellation::default(),
        cx,
    )
    .await
    .unwrap();
    cx.run_until_parked();

    let session_workspace = multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(*multi_workspace.workspace(), first_workspace);
        let session_workspace = multi_workspace
            .workspaces()
            .find(|workspace| **workspace != first_workspace)
            .cloned()
            .expect("the project of the session is loaded");
        assert!(multi_workspace.is_in_background(&session_workspace));
        session_workspace
    });
    wait_for_git(&session_workspace, cx).await;
    let session = session_workspace
        .read_with(cx, |workspace, cx| open_session(workspace, cx))
        .expect("the worktree is that of a session");
    assert_eq!(session.part.base_branch.as_deref(), Some("main"));
    let panel = agent_panel(&session_workspace, cx);
    let shown = panel.read_with(cx, |panel, cx| panel.active_thread_id(cx));
    assert_eq!(
        conversation_of(&session.record),
        shown.map(SessionConversation::Thread)
    );
    assert_eq!(git(&app, &["branch", "--show-current"]), "main");
}

#[gpui::test]
async fn test_the_counted_lines_are_those_of_the_review(cx: &mut TestAppContext) {
    let folder = project_folder(true);
    let app = folder.path().join("app");
    let (_, workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    use_stub_agent(cx);
    let session = start_now(&workspace, None, cx).await.unwrap();

    std::fs::write(app.join("committed.txt"), "1\n2\n3\n").unwrap();
    git(&app, &["add", "--all"]);
    git(&app, &["commit", "--quiet", "-m", "Second"]);
    std::fs::write(app.join("a.txt"), "changed\nadded\n").unwrap();
    std::fs::write(app.join("new.txt"), "new\n").unwrap();
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let head = git(&app, &["rev-parse", "HEAD"]);
    wait_until(cx, |cx| {
        project.read_with(cx, |project, cx| {
            let repository = project.active_repository(cx).unwrap();
            let repository = repository.read(cx);
            repository
                .head_commit
                .as_ref()
                .is_some_and(|commit| commit.sha == head)
                && repository.cached_status().count() == 2
        })
    });

    let counting = cx.update(|_, cx| {
        let repositories = changed_repositories(Some(session), &project, cx);
        count_changes(&repositories, cx)
    });
    let expected = LineCounts {
        added: 6,
        removed: 1,
    };
    assert_eq!(counting.await.unwrap(), expected);

    for (kind, expected) in [
        (ReviewKind::SinceStart, expected),
        (
            ReviewKind::Uncommitted,
            LineCounts {
                added: 3,
                removed: 1,
            },
        ),
    ] {
        cx.update(|window, cx| open_review(&workspace, Some(session), kind, window, cx));
        wait_until(cx, |cx| {
            workspace.read_with(cx, |workspace, cx| {
                let review = workspace
                    .active_item(cx)
                    .and_then(|item| item.act_as::<SplittableEditor>(cx));
                let Some(review) = review else {
                    return false;
                };
                let editor = review.read(cx).rhs_editor().read(cx);
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                snapshot.total_changed_lines() == (expected.added, expected.removed)
            })
        });
        // The comments of the review go to the session that it was opened for.
        workspace.update(cx, |workspace, cx| {
            let target = Target::in_front(workspace, cx).unwrap();
            assert_eq!(target.owner, cx.entity());
            assert_eq!(target.session, Some(session));
        });
    }
}

/// Shows the header of a new session where the title bar of the window is. The header is there as
/// long as its tab.
async fn show_header(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (SessionConversation, Entity<AgentSessionTab>) {
    use_stub_agent(cx);
    let session = start_now(workspace, None, cx).await.unwrap();
    let roots = workspace.read_with(cx, |workspace, cx| workspace.root_paths(cx));
    let project = SessionProject {
        folders: PathList::new(&roots),
        remote: None,
    };
    let opening =
        cx.update(|window, cx| agent_ui::open_session(session, project, true, window, cx));
    let tab = opening.await.unwrap();
    cx.update(|window, cx| {
        let header = session_header(tab.clone(), window, cx);
        workspace.update(cx, |workspace, cx| {
            workspace.set_titlebar_item(header, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-header").is_some());
    (session, tab)
}

#[gpui::test]
async fn test_the_header_counts_the_lines_of_a_repository(cx: &mut TestAppContext) {
    let folder = project_folder(true);
    let app = folder.path().join("app");
    let (_, workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    let (session, _tab) = show_header(&workspace, cx).await;
    assert!(cx.debug_bounds("review-session").is_some());

    let lines = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| SessionStore::global(cx).read(cx).extras(session).lines)
    };
    wait_until(cx, |cx| lines(cx) == Some(LineCounts::default()));
    std::fs::write(app.join("new.txt"), "1\n2\n").unwrap();
    let expected = LineCounts {
        added: 2,
        removed: 0,
    };
    wait_until(cx, |cx| lines(cx) == Some(expected));
}

#[gpui::test]
async fn test_a_folder_without_git_has_no_button_for_a_review(cx: &mut TestAppContext) {
    let folder = project_folder(false);
    let (_, workspace, mut cx) = open_project(&folder.path().join("app"), cx).await;
    let cx = &mut cx;
    let _shown = show_header(&workspace, cx).await;
    assert!(cx.debug_bounds("review-session").is_none());
}

/// Puts a made-up agent into the search path that terminals get.
fn install_agent(folder: &Path, cx: &mut VisualTestContext) {
    let name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    std::fs::create_dir_all(folder).unwrap();
    std::fs::write(folder.join(name), "").unwrap();
    let folder = folder.to_str().unwrap().to_string();
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.terminal.get_or_insert_default().project.env =
                    Some([("PATH".to_string(), folder)].into_iter().collect());
            });
        });
    });
}

fn outside_start(folder: &Path) -> OutsideStart {
    OutsideStart {
        folder: folder.to_path_buf(),
        agent: "claude".into(),
        options: TerminalAgentOptions {
            name: Some("Fix the login".into()),
            ..TerminalAgentOptions::default()
        },
        prompt: Some("Look at the login first.".into()),
        in_new_worktree: false,
        branch: None,
    }
}

/// Runs the start until its session is there, and then reports for its agent what `reported` says.
fn start_outside(
    request: OutsideStart,
    multi_workspace: &Entity<MultiWorkspace>,
    reported: Option<ReportedState>,
    cx: &mut VisualTestContext,
) -> anyhow::Result<OutsideSession> {
    let known = terminal_ids(multi_workspace, cx);
    let starting =
        cx.update(|_, cx| cx.spawn(async move |cx| start_from_outside(request, cx).await));
    let mut starting = Some(starting);
    let mut has_reported = false;
    let mut result = None;
    wait_until(cx, |cx| {
        let new = terminal_ids(multi_workspace, cx)
            .into_iter()
            .find(|(_, terminal_id)| !known.iter().any(|(_, known)| known == terminal_id));
        if let Some((panel, terminal_id)) = new
            && let Some(state) = reported
            && !std::mem::replace(&mut has_reported, true)
        {
            panel.update_in(cx, |panel, window, cx| {
                panel.report_test_agent(terminal_id, state, window, cx);
            });
        }
        // As long as a script waits for the agent.
        cx.executor().advance_clock(Duration::from_secs(1));
        if starting
            .as_ref()
            .is_some_and(|starting| starting.is_ready())
        {
            result = starting.take();
        }
        result.is_some()
    });
    smol::block_on(result.unwrap())
}

fn terminal_ids(
    multi_workspace: &Entity<MultiWorkspace>,
    cx: &mut VisualTestContext,
) -> Vec<(Entity<AgentPanel>, TerminalId)> {
    multi_workspace.read_with(cx, |multi_workspace, cx| {
        multi_workspace
            .workspaces()
            .filter_map(|workspace| workspace.read(cx).panel::<AgentPanel>(cx))
            .flat_map(|panel| {
                let terminals = panel.read(cx).terminals(cx);
                terminals
                    .into_iter()
                    .map(move |terminal| (panel.clone(), terminal.id))
            })
            .collect()
    })
}

fn use_session_tabs(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.set_global(SessionTabs {
            toggle_list: |_, _| {},
            focus_list: |_, _| {},
            step: |_, _, _| {},
        });
    });
}

#[gpui::test]
async fn test_a_script_starts_a_session_in_a_project_that_is_not_open(cx: &mut TestAppContext) {
    let shown = project_folder(true);
    let other = project_folder(true);
    let (multi_workspace, workspace, mut cx) = open_project(&shown.path().join("app"), cx).await;
    let cx = &mut cx;
    use_session_tabs(cx);
    install_agent(&shown.path().join("tools"), cx);

    let folder = other.path().join("app");
    let session = start_outside(
        outside_start(&folder),
        &multi_workspace,
        Some(ReportedState::Working),
        cx,
    )
    .unwrap();
    assert_eq!(session.name.as_deref(), Some("Fix the login"));
    assert_eq!(
        session.folder.canonicalize().unwrap(),
        folder.canonicalize().unwrap()
    );
    assert_eq!(session.branch, None);
    assert_eq!(session.prompt, Some(PromptState::Sent));
    assert_eq!(session.problem, None);
    multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(*multi_workspace.workspace(), workspace);
        assert_eq!(multi_workspace.workspaces().count(), 2);
    });
    let titles = workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<AgentSessionTab>(cx)
            .map(|tab| tab.read(cx).tab_content_text(0, cx))
            .collect::<Vec<_>>()
    });
    assert_eq!(titles, ["Fix the login"]);

    // An agent that asks something first keeps the prompt, and the script learns that.
    let session = start_outside(
        outside_start(&folder),
        &multi_workspace,
        Some(ReportedState::Ready),
        cx,
    )
    .unwrap();
    assert_eq!(session.prompt, Some(PromptState::Waiting));
    assert!(session.problem.unwrap().contains("Look at its tab"));
    let without_prompt = OutsideStart {
        prompt: None,
        ..outside_start(&folder)
    };
    let session = start_outside(
        without_prompt,
        &multi_workspace,
        Some(ReportedState::Ready),
        cx,
    )
    .unwrap();
    assert_eq!((session.prompt, session.problem), (None, None));
}

#[gpui::test]
async fn test_a_script_starts_a_session_in_a_new_worktree(cx: &mut TestAppContext) {
    let shown = project_folder(true);
    let other = project_folder(true);
    let (multi_workspace, workspace, mut cx) = open_project(&shown.path().join("app"), cx).await;
    let cx = &mut cx;
    use_session_tabs(cx);
    install_agent(&shown.path().join("tools"), cx);

    let folder = other.path().join("app");
    let in_worktree = |branch: Option<&str>| OutsideStart {
        in_new_worktree: true,
        branch: branch.map(str::to_string),
        ..outside_start(&folder)
    };
    for (branch, expected) in [
        (None, "feather/fix-the-login"),
        (Some("task/login"), "task/login"),
    ] {
        let session = start_outside(
            in_worktree(branch),
            &multi_workspace,
            Some(ReportedState::Working),
            cx,
        )
        .unwrap();
        assert_eq!(session.branch.as_deref(), Some(expected));
        assert_ne!(session.folder, folder);
        assert_eq!(
            git(&session.folder, &["branch", "--show-current"]),
            expected
        );
    }
    assert_eq!(git(&folder, &["branch", "--show-current"]), "main");
    multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(*multi_workspace.workspace(), workspace);
    });

    let worktrees = git(&folder, &["worktree", "list"]);
    let error = start_outside(in_worktree(Some("task/login")), &multi_workspace, None, cx);
    assert_eq!(
        error.unwrap_err().to_string(),
        "The branch “task/login” exists already."
    );
    assert_eq!(git(&folder, &["worktree", "list"]), worktrees);
}

#[gpui::test]
async fn test_a_script_starts_nothing_where_the_user_would_not_see_it(cx: &mut TestAppContext) {
    let shown = project_folder(true);
    let other = project_folder(true);
    // As the app opens a project, without the short names of Windows.
    let app = shown.path().join("app").canonicalize().unwrap();
    let app = util::paths::SanitizedPath::new(&app)
        .as_path()
        .to_path_buf();
    let (multi_workspace, _, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    use_session_tabs(cx);
    install_agent(&shown.path().join("tools"), cx);
    cx.update(|window, cx| {
        feather_hidden_windows::init(
            HiddenWindowHooks {
                may_close: |_, _| Task::ready(true),
                keep_alive: |_, _| Task::ready(true),
                show: |_, _| panic!("a script shows no window"),
                may_restart: |_| Task::ready(true),
                before_restart: |_| Task::ready(()),
                may_leave: |_, _| Task::ready(Some(Vec::new())),
                before_leaving: |_, _, _| Task::ready(()),
            },
            cx,
        );
        let window = window.window_handle().downcast::<MultiWorkspace>().unwrap();
        feather_hidden_windows::mark_hidden(window, cx);
    });

    for (folder, reason) in [
        (app.clone(), "a window that was closed"),
        (other.path().join("app"), "Feather has no window open"),
    ] {
        let error = start_outside(outside_start(&folder), &multi_workspace, None, cx).unwrap_err();
        assert!(error.to_string().contains(reason), "{error:#}");
    }
    assert!(terminal_ids(&multi_workspace, cx).is_empty());
    multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(multi_workspace.workspaces().count(), 1);
    });
}

#[gpui::test]
async fn test_a_launch_that_fails_takes_the_worktree_back(cx: &mut TestAppContext) {
    let shown = project_folder(true);
    let app = shown.path().join("app");
    let (multi_workspace, workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    use_session_tabs(cx);
    let before = git(&app, &["worktree", "list"]);

    // Nothing is installed, and `start_session` does not look before it starts the agent.
    let project = workspace.update(cx, |workspace, cx| load_project(workspace, cx));
    let project = project.await.unwrap();
    let claude = feather_terminal_agents::TerminalAgent::by_id("claude").unwrap();
    let new_session = NewSession {
        is_from_outside: true,
        ..request(SessionAgent::AgentInTerminal(claude))
    };
    let started = cx.update(|window, cx| {
        start_session(
            workspace.downgrade(),
            project,
            new_session,
            Cancellation::default(),
            window,
            cx,
        )
    });
    let error = started.await.map(|_| ()).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "Claude Code is not installed on this computer."
    );
    cx.run_until_parked();
    assert_eq!(git(&app, &["worktree", "list"]), before);
    assert_eq!(git(&app, &["branch", "--list", "feather/*"]), "");
    assert!(terminal_ids(&multi_workspace, cx).is_empty());
    multi_workspace.read_with(cx, |multi_workspace, _| {
        assert_eq!(multi_workspace.workspaces().count(), 1);
    });
}

#[gpui::test]
async fn test_a_window_that_closes_leaves_no_worktree(cx: &mut TestAppContext) {
    let shown = project_folder(true);
    let app = shown.path().join("app");
    let (_, workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    use_session_tabs(cx);
    let before = git(&app, &["worktree", "list"]);

    let project = workspace.update(cx, |workspace, cx| load_project(workspace, cx));
    let project = project.await.unwrap();
    let started = cx.update(|window, cx| {
        start_session(
            workspace.downgrade(),
            project,
            request(SessionAgent::Agent(Agent::Stub)),
            Cancellation::default(),
            window,
            cx,
        )
    });
    // The folder is made right before Git makes the worktree in it.
    let worktrees = shown.path().join("worktrees");
    wait_until(cx, |_| worktrees.exists());
    cx.update(|window, _| window.remove_window());
    assert!(started.await.is_err());
    assert_eq!(git(&app, &["worktree", "list"]), before);
    assert_eq!(git(&app, &["branch", "--list", "feather/*"]), "");
    assert!(!worktrees.exists());
}

/// Starts a session in a new worktree for a script, and closes the window on the way.
async fn close_window_during_a_start(closes_with_the_tab: bool, cx: &mut TestAppContext) {
    let shown = project_folder(true);
    let app = shown.path().join("app");
    let (multi_workspace, workspace, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    use_session_tabs(cx);
    install_agent(&shown.path().join("tools"), cx);
    let before = git(&app, &["worktree", "list"]);
    if closes_with_the_tab {
        // It is there before the terminal of the agent opens.
        cx.update(|_, cx| {
            cx.observe_new(|_: &mut AgentSessionTab, window, _| {
                window.unwrap().remove_window();
            })
            .detach();
        });
    }

    let request = OutsideStart {
        in_new_worktree: true,
        ..outside_start(&app)
    };
    let mut starting =
        Some(cx.update(|_, cx| cx.spawn(async move |cx| start_from_outside(request, cx).await)));
    if !closes_with_the_tab {
        wait_until(cx, |cx| !terminal_ids(&multi_workspace, cx).is_empty());
        cx.update(|window, _| window.remove_window());
    }
    // As in the app, where only the window holds them.
    drop((multi_workspace, workspace));
    let mut result = None;
    wait_until(cx, |_| {
        if starting
            .as_ref()
            .is_some_and(|starting| starting.is_ready())
        {
            result = starting.take();
        }
        result.is_some()
    });
    let error = result.unwrap().await.unwrap_err();
    assert!(error.to_string().contains("was closed before"), "{error:#}");
    cx.run_until_parked();
    assert_eq!(git(&app, &["worktree", "list"]), before);
    assert_eq!(git(&app, &["branch", "--list", "feather/*"]), "");
    let saved = cx.cx.update(|cx| {
        TerminalThreadMetadataStore::global(cx)
            .read(cx)
            .entries()
            .count()
    });
    assert_eq!(saved, 0);
}

#[gpui::test]
async fn test_a_script_gets_an_answer_when_the_window_closes_before_the_terminal_opens(
    cx: &mut TestAppContext,
) {
    close_window_during_a_start(true, cx).await;
}

#[gpui::test]
async fn test_a_script_gets_an_answer_when_the_window_closes_before_the_agent_is_at_work(
    cx: &mut TestAppContext,
) {
    close_window_during_a_start(false, cx).await;
}

#[gpui::test]
async fn test_a_script_learns_why_nothing_was_started(cx: &mut TestAppContext) {
    let shown = project_folder(false);
    let app = shown.path().join("app");
    let (multi_workspace, _, mut cx) = open_project(&app, cx).await;
    let cx = &mut cx;
    use_session_tabs(cx);

    let error = start_outside(outside_start(&app), &multi_workspace, None, cx).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Claude Code is not installed on this computer."
    );
    install_agent(&shown.path().join("tools"), cx);
    let mut with_line_break = outside_start(&app);
    with_line_break.options.name = Some("Fix\nthe login".into());
    let error = start_outside(with_line_break, &multi_workspace, None, cx).unwrap_err();
    assert_eq!(
        error.to_string(),
        "A command line cannot have control characters."
    );
    let in_worktree = OutsideStart {
        in_new_worktree: true,
        ..outside_start(&app)
    };
    let error = start_outside(in_worktree, &multi_workspace, None, cx).unwrap_err();
    assert!(
        error.to_string().contains("needs a Git repository"),
        "{error:#}"
    );
    assert!(terminal_ids(&multi_workspace, cx).is_empty());
}
