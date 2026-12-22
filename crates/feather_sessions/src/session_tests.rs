//! Tests of whole sessions, with real repositories and a made-up agent.

use std::path::Path;

use agent_ui::{
    Agent, AgentPanel, SessionConversation,
    terminal_thread_metadata_store::TerminalThreadMetadataStore,
    thread_metadata_store::ThreadMetadataStore,
};
use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use tempfile::TempDir;
use util::command::new_command;
use workspace::{MultiWorkspace, Workspace};
use zed_actions::feather_sessions::NewSession as OpenNewSession;

use crate::{
    new_session_modal::NewSessionModal,
    session::{
        NewSession, ProjectInfo, SessionAgent, conversation_of, is_cancellation, load_project,
        open_session, start_session,
    },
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
        agent,
        branch: "feather/fix-the-login-bug".into(),
        base: None,
        take_changes: false,
        copy_files: true,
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
    session.await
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
    cx.dispatch_action(OpenNewSession);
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
