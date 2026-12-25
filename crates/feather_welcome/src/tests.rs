use fs::FakeFs;
use gpui::{TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use util::path;
use workspace::MultiWorkspace;

use super::*;

#[gpui::test]
async fn test_the_branch_of_a_folder_and_of_a_worktree(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/work"),
        serde_json::json!({
            "shop": { ".git": { "HEAD": "ref: refs/heads/feature/cart\n" } },
            "detached": { ".git": { "HEAD": "0123456789abcdef\n" } },
            "linked": { ".git": "gitdir: ../shop/.git\n" },
            "plain": {},
        }),
    )
    .await;
    let branch = async |folder: &str| {
        read_branch(&Path::new(path!("/work")).join(folder), fs.as_ref()).await
    };

    assert_eq!(branch("shop").await.as_deref(), Some("feature/cart"));
    assert_eq!(branch("detached").await.as_deref(), Some("0123456"));
    assert!(branch("linked").await.is_some());
    assert_eq!(branch("plain").await, None);
}

async fn init_window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        init(cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/shop"), serde_json::json!({ "notes.md": "" }))
        .await;
    let project = Project::test(fs, [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    (workspace, cx)
}

#[gpui::test]
async fn test_a_window_without_a_project_shows_the_welcome_screen(cx: &mut TestAppContext) {
    let (workspace, cx) = init_window(cx).await;
    assert!(workspace.read_with(cx, |workspace, cx| workspace.shows_welcome_screen(cx)));

    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/shop"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    assert!(!workspace.read_with(cx, |workspace, cx| workspace.shows_welcome_screen(cx)));
}

#[gpui::test]
async fn test_a_project_of_the_list_is_removed_only_after_a_question(cx: &mut TestAppContext) {
    let (workspace, cx) = init_window(cx).await;
    let screen = workspace
        .read_with(cx, |workspace, _| workspace.welcome_screen())
        .and_then(|view| view.downcast::<WelcomeScreen>().ok())
        .expect("the welcome screen");
    let project = RecentProject {
        workspace: RecentWorkspace {
            workspace_id: Default::default(),
            location: SerializedWorkspaceLocation::Local,
            paths: Default::default(),
            identity_paths: Default::default(),
            path_style: None,
            timestamp: Default::default(),
        },
        folders: Vec::new(),
        name: "shop".into(),
        path: "shop".into(),
        branch: None,
    };
    screen.update(cx, |screen, _| screen.recent = Some(vec![project.clone()]));

    screen.update_in(cx, |screen, window, cx| {
        screen.remove_from_recent(project, window, cx)
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.recent.as_ref().map(Vec::len), Some(1));
    });
}

fn listed(name: &str) -> RecentProject {
    RecentProject {
        workspace: RecentWorkspace {
            workspace_id: Default::default(),
            location: SerializedWorkspaceLocation::Local,
            paths: Default::default(),
            identity_paths: Default::default(),
            path_style: None,
            timestamp: Default::default(),
        },
        folders: vec![PathBuf::from(name)],
        name: name.to_string().into(),
        path: name.to_string().into(),
        branch: None,
    }
}

fn line_names(lines: Vec<Line>) -> Vec<String> {
    lines
        .into_iter()
        .map(|line| match line {
            Line::Group { name, .. } => format!("[{name}]"),
            Line::Project { project, .. } => project.name.to_string(),
        })
        .collect()
}

#[gpui::test]
async fn test_project_groups_are_listed_and_kept(cx: &mut TestAppContext) {
    let (workspace, cx) = init_window(cx).await;
    let screen = workspace
        .read_with(cx, |workspace, _| workspace.welcome_screen())
        .and_then(|view| view.downcast::<WelcomeScreen>().ok())
        .expect("the welcome screen");
    let projects = [listed("shop"), listed("blog")];
    screen.update_in(cx, |screen, window, cx| {
        screen.recent = Some(projects.to_vec());
        screen.start_naming(Naming::New(Some(projects[1].key())), window, cx);
    });
    cx.run_until_parked();
    screen.update_in(cx, |screen, window, cx| {
        // A group without a name is not made.
        screen.confirm_name(window, cx);
        assert!(screen.groups.0.is_empty());
        let field = screen.name_field.clone().expect("the name field");
        field.update(cx, |field, cx| field.set_text("Work", window, cx));
        screen.confirm_name(window, cx);
        assert_eq!(line_names(screen.lines(cx)), ["[Work]", "blog", "shop"]);

        screen.groups.toggle(0);
        assert_eq!(line_names(screen.lines(cx)), ["[Work]", "shop"]);
        assert_eq!(screen.matching_projects(cx).len(), 1);
        screen.save_groups(cx);
    });
    cx.run_until_parked();

    screen.update(cx, |screen, cx| {
        screen.groups = ProjectGroups::default();
        screen.load_recent_projects(cx);
    });
    cx.run_until_parked();
    screen.update(cx, |screen, cx| {
        screen.recent = Some(projects.to_vec());
        assert_eq!(line_names(screen.lines(cx)), ["[Work]", "shop"]);
        screen.groups.remove(0);
        assert_eq!(line_names(screen.lines(cx)), ["shop", "blog"]);
    });
}

#[gpui::test]
async fn test_groups_that_cannot_be_read_are_not_written_over(cx: &mut TestAppContext) {
    let (workspace, cx) = init_window(cx).await;
    let screen = workspace
        .read_with(cx, |workspace, _| workspace.welcome_screen())
        .and_then(|view| view.downcast::<WelcomeScreen>().ok())
        .expect("the welcome screen");
    let store = cx.update(|_, cx| KeyValueStore::global(cx));
    store
        .write_kvp(STORE_KEY.to_string(), "not groups".to_string())
        .await
        .unwrap();
    screen.update(cx, |screen, cx| screen.load_recent_projects(cx));
    cx.run_until_parked();

    screen.update_in(cx, |screen, window, cx| {
        screen.start_naming(Naming::New(None), window, cx);
    });
    cx.run_until_parked();
    screen.update_in(cx, |screen, window, cx| {
        let field = screen.name_field.clone().expect("the name field");
        field.update(cx, |field, cx| field.set_text("Work", window, cx));
        screen.confirm_name(window, cx);
    });
    cx.run_until_parked();

    let saved = store.read_kvp(STORE_KEY).unwrap();
    assert_eq!(saved.as_deref(), Some("not groups"));
    screen.read_with(cx, |screen, _| {
        let error = screen.error.as_ref().expect("a message");
        assert!(error.contains("not kept"), "{error}");
    });
}

#[gpui::test]
async fn test_tab_leaves_the_search_field(cx: &mut TestAppContext) {
    let (workspace, cx) = init_window(cx).await;
    let screen = workspace
        .read_with(cx, |workspace, _| workspace.welcome_screen())
        .and_then(|view| view.downcast::<WelcomeScreen>().ok())
        .expect("the welcome screen");
    let is_searching = |cx: &mut VisualTestContext| {
        screen.update_in(cx, |screen, window, cx| {
            screen
                .search
                .as_ref()
                .is_some_and(|search| search.focus_handle(cx).contains_focused(window, cx))
        })
    };
    assert!(is_searching(cx));

    cx.dispatch_action(FocusNext);
    cx.run_until_parked();

    assert!(!is_searching(cx));
}
