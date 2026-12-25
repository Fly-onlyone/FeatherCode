use std::sync::Mutex;

use fs::FakeFs;
use gpui::{TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use util::path;
use workspace::MultiWorkspace;

use super::*;

/// Records what would run, and fails where `failure` says so.
fn fake_runner(failure: Option<&'static str>) -> (ProjectRunner, Arc<Mutex<Vec<String>>>) {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let runner: ProjectRunner = Arc::new({
        let ran = ran.clone();
        move |command: ProjectCommand| {
            if let Ok(mut ran) = ran.lock() {
                ran.push(command.shown());
            }
            async move {
                match failure {
                    Some(failure) => Err(failure.to_string()),
                    None => Ok(()),
                }
            }
            .boxed()
        }
    });
    (runner, ran)
}

fn ran(commands: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    commands.lock().map(|ran| ran.clone()).unwrap_or_default()
}

fn planned(template: ProjectTemplate, folder_exists: bool, with_git: bool) -> Vec<String> {
    plan(
        template,
        "shop",
        Path::new(path!("/work")),
        with_git,
        folder_exists,
        "python3",
    )
    .commands
    .iter()
    .map(ProjectCommand::shown)
    .collect()
}

#[test]
fn test_the_commands_of_the_templates() {
    assert_eq!(
        planned(ProjectTemplate::Rust, false, true),
        ["cargo new --vcs git shop"]
    );
    assert_eq!(
        planned(ProjectTemplate::Rust, true, false),
        ["cargo init --vcs none --name shop"]
    );
    assert_eq!(
        planned(ProjectTemplate::Python, false, true),
        ["python3 -I -m venv .venv", "git init"]
    );
    assert_eq!(
        planned(ProjectTemplate::Node, false, false),
        ["npm init -y"]
    );
    assert_eq!(
        planned(ProjectTemplate::Go, false, false),
        ["go mod init shop"]
    );
    assert!(planned(ProjectTemplate::Empty, false, false).is_empty());
}

#[test]
fn test_names_that_are_refused() {
    for name in ["", "-shop", "a/b", "a\\b", "..", "shop.", "a:b"] {
        assert!(name_problem(name).is_some(), "{name:?}");
    }
    for name in ["shop", "my shop", "shop_2", ".config"] {
        assert_eq!(name_problem(name), None, "{name:?}");
    }
}

#[gpui::test]
async fn test_a_file_that_is_there_is_not_written_over(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/work/shop"),
        serde_json::json!({ "main.py": "mine\n" }),
    )
    .await;
    let (runner, commands) = fake_runner(None);
    let project = plan(
        ProjectTemplate::Python,
        "shop",
        Path::new(path!("/work")),
        false,
        true,
        "python3",
    );

    create_project(project, fs.clone(), runner).await.unwrap();

    assert_eq!(ran(&commands), ["python3 -I -m venv .venv"]);
    let main = fs.load(Path::new(path!("/work/shop/main.py"))).await;
    assert_eq!(main.unwrap(), "mine\n");
    assert!(fs.is_file(Path::new(path!("/work/shop/.gitignore"))).await);
}

#[gpui::test]
async fn test_a_failed_command_stops_and_says_why(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/work"), serde_json::json!({})).await;
    let (runner, commands) = fake_runner(Some("npm is missing"));
    let project = plan(
        ProjectTemplate::Node,
        "shop",
        Path::new(path!("/work")),
        true,
        false,
        "python3",
    );

    let outcome = create_project(project, fs.clone(), runner).await;

    assert_eq!(outcome, Err("npm is missing".to_string()));
    assert_eq!(ran(&commands), ["npm init -y"]);
    assert!(!fs.is_file(Path::new(path!("/work/shop/index.js"))).await);
}

#[gpui::test]
async fn test_a_manifest_that_is_there_stops_the_template(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/work/shop"),
        serde_json::json!({ "package.json": "{}" }),
    )
    .await;
    let (runner, commands) = fake_runner(None);
    let project = plan(
        ProjectTemplate::Node,
        "shop",
        Path::new(path!("/work")),
        false,
        true,
        "python3",
    );

    let outcome = create_project(project, fs, runner).await;

    assert!(outcome.is_err_and(|error| error.contains("package.json")));
    assert!(ran(&commands).is_empty());
}

async fn init_dialog(
    fs: Arc<FakeFs>,
    cx: &mut TestAppContext,
) -> (Entity<NewProjectDialog>, &mut VisualTestContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
    });
    let project = Project::test(fs, [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let dialog = workspace.update_in(cx, |workspace, window, cx| {
        NewProjectDialog::open(workspace, window, cx);
        workspace.active_modal::<NewProjectDialog>(cx)
    });
    cx.run_until_parked();
    (dialog.expect("the dialog"), cx)
}

#[gpui::test]
async fn test_cancelling_at_a_folder_with_files_changes_nothing(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/work/shop"),
        serde_json::json!({ "notes.txt": "mine" }),
    )
    .await;
    let (runner, commands) = fake_runner(None);
    cx.update(|cx| cx.set_global(RunnerOverride(runner)));
    let (dialog, cx) = init_dialog(fs.clone(), cx).await;

    dialog.update_in(cx, |dialog, window, cx| {
        let name = dialog.name.read(cx).editor().clone();
        name.set_text("shop", window, cx);
        let location = dialog.location.read(cx).editor().clone();
        location.set_text(path!("/work"), window, cx);
        dialog.template = ProjectTemplate::Python;
        dialog.create(window, cx);
    });
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    assert!(ran(&commands).is_empty());
    assert!(!fs.is_file(Path::new(path!("/work/shop/main.py"))).await);
    dialog.read_with(cx, |dialog, _| assert!(!dialog.is_creating));
}

#[gpui::test]
async fn test_the_preview_names_the_command_that_will_run(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/work/shop"), serde_json::json!({}))
        .await;
    let (dialog, cx) = init_dialog(fs, cx).await;
    let preview = |name: &str, cx: &mut VisualTestContext| {
        dialog.update_in(cx, |dialog, window, cx| {
            let location = dialog.location.read(cx).editor().clone();
            location.set_text(path!("/work"), window, cx);
            let field = dialog.name.read(cx).editor().clone();
            field.set_text(name, window, cx);
            dialog.template = ProjectTemplate::Rust;
        });
        cx.run_until_parked();
        dialog.read_with(cx, |dialog, cx| dialog.preview_lines(cx))
    };

    let lines = preview("shop", cx);
    assert!(
        lines.contains(&"Runs: cargo init --vcs git --name shop".to_string()),
        "{lines:?}"
    );
    let lines = preview("blog", cx);
    assert!(
        lines.contains(&"Runs: cargo new --vcs git blog".to_string()),
        "{lines:?}"
    );
}

#[gpui::test]
async fn test_the_dialog_stays_and_shows_an_error(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/work"), serde_json::json!({})).await;
    let (runner, _) = fake_runner(Some("go failed"));
    cx.update(|cx| cx.set_global(RunnerOverride(runner)));
    let (dialog, cx) = init_dialog(fs, cx).await;

    dialog.update_in(cx, |dialog, window, cx| {
        let location = dialog.location.read(cx).editor().clone();
        location.set_text(path!("/work"), window, cx);
        dialog.template = ProjectTemplate::Go;
        dialog.create(window, cx);
    });
    cx.run_until_parked();

    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.error.as_deref(), Some("go failed"));
        assert!(!dialog.is_creating);
    });
}

#[gpui::test]
async fn test_tab_reaches_the_buttons_and_enter_on_one_does_not_create(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/work"), serde_json::json!({})).await;
    let (runner, commands) = fake_runner(None);
    cx.update(|cx| cx.set_global(RunnerOverride(runner)));
    let (dialog, cx) = init_dialog(fs, cx).await;

    dialog.update_in(cx, |dialog, window, cx| {
        let location = dialog.location.read(cx).editor().clone();
        location.set_text(path!("/work"), window, cx);
        dialog.template = ProjectTemplate::Go;
        let name = dialog.name.focus_handle(cx);
        window.focus(&name, cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(menu::SelectNext);
    cx.run_until_parked();
    dialog.update_in(cx, |dialog, window, cx| {
        assert!(
            dialog
                .location
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
    });

    // The button after the location is "Browse".
    cx.dispatch_action(menu::SelectNext);
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(ran(&commands).is_empty());
}
