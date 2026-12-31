use super::*;
use crate::{
    hosted_projects::IDLE_TIME,
    open_files::{OpenFile, open_text},
    test_support::{Fixture, add_worktree, capabilities, repository, wait},
};
use collections::HashSet;
use gpui::TestAppContext;
use language::FakeLspAdapter;
use project::trusted_worktrees::{self, PathTrust};
use serde_json::json;
use std::{cell::RefCell, time::Duration};
use util::path;
use workspace::Workspace;

async fn place(session: &ToolSession, path: &str, cx: &mut TestAppContext) -> Result<Place> {
    place_of(session, path, &mut cx.to_async()).await
}

async fn text(place: &Place, cx: &mut TestAppContext) -> String {
    let buffer = open_text(place, &mut cx.to_async()).await.unwrap();
    buffer.read_with(cx, |buffer, _| buffer.text())
}

async fn refusal(session: &ToolSession, path: &str, cx: &mut TestAppContext) -> String {
    match place(session, path, cx).await {
        Ok(place) => panic!("{} was not refused", place.abs_path.display()),
        Err(error) => error.to_string(),
    }
}

#[gpui::test]
async fn the_project_answers_for_its_own_files(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (project, session) = fixture.rust_project(cx).await;
    let place = place(&session, path!("/project/main.rs"), cx)
        .await
        .unwrap();
    assert_eq!(place.project, project);
    assert_eq!(place.path.path.as_unix_str(), "main.rs");
}

#[gpui::test]
async fn a_worktree_inside_the_main_checkout_answers_from_its_own_files(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    repository(&fixture, path!("/repo")).await;
    let folder = path!("/repo/.claude/worktrees/feature");
    add_worktree(&fixture, path!("/repo"), "feature", folder).await;
    let project = fixture.open(&[path!("/repo")], cx).await;
    let session = fixture.session(&project);

    let file = path!("/repo/.claude/worktrees/feature/main.rs");
    let in_worktree = place(&session, file, cx).await.unwrap();
    assert_ne!(in_worktree.project, project);
    assert_eq!(in_worktree.path.path.as_unix_str(), "main.rs");
    assert_eq!(text(&in_worktree, cx).await, "fn worktree() {}\n");

    let in_checkout = place(&session, path!("/repo/main.rs"), cx).await.unwrap();
    assert_eq!(in_checkout.project, project);
    assert_eq!(text(&in_checkout, cx).await, "fn main_checkout() {}\n");
}

#[gpui::test]
async fn a_worktree_that_is_open_in_a_window_answers(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    repository(&fixture, path!("/repo")).await;
    add_worktree(&fixture, path!("/repo"), "feature", path!("/feature")).await;
    let project = fixture.open(&[path!("/repo")], cx).await;
    let session = fixture.session(&project);
    let shown = fixture.open(&[path!("/feature")], cx).await;
    let app_state = fixture.app_state.clone();
    let (_workspace, cx) = cx.add_window_view({
        let shown = shown.clone();
        move |window, cx| Workspace::new(None, shown, app_state, window, cx)
    });
    let place = place(&session, path!("/feature/main.rs"), cx)
        .await
        .unwrap();
    assert_eq!(place.project, shown);

    // The other way round, the session of the worktree cannot make Feather load the main checkout.
    let session = fixture.session(&shown);
    let refusal = refusal(&session, path!("/repo/main.rs"), cx).await;
    assert!(
        refusal.contains("is outside this session's project"),
        "{refusal}"
    );
}

#[gpui::test]
async fn a_folder_that_only_claims_to_be_a_worktree_is_refused(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    repository(&fixture, path!("/repo")).await;
    add_worktree(&fixture, path!("/repo"), "feature", path!("/feature")).await;
    let git_folder = Path::new(path!("/repo")).join(".git/worktrees/feature");
    for folder in [path!("/claims"), path!("/repo/vendor/claims")] {
        fixture
            .fs
            .insert_tree(
                folder,
                json!({
                    ".git": format!("gitdir: {}", git_folder.display()),
                    "main.rs": "",
                }),
            )
            .await;
    }
    let project = fixture.open(&[path!("/repo")], cx).await;
    let session = fixture.session(&project);
    for file in [
        path!("/claims/main.rs"),
        path!("/repo/vendor/claims/main.rs"),
    ] {
        let refusal = refusal(&session, file, cx).await;
        assert!(
            refusal.contains("is outside this session's project"),
            "{refusal}"
        );
    }
}

#[gpui::test]
async fn other_paths_are_refused_with_a_reason(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (project, session) = fixture.rust_project(cx).await;
    repository(&fixture, path!("/unrelated")).await;
    fixture
        .fs
        .insert_tree(path!("/plain"), json!({ "a.rs": "" }))
        .await;

    let relative = refusal(&session, "main.rs", cx).await;
    assert!(relative.contains("is not an absolute path"), "{relative}");
    let missing = refusal(&session, path!("/project/missing.rs"), cx).await;
    assert!(missing.contains("does not exist"), "{missing}");
    for file in [path!("/unrelated/main.rs"), path!("/plain/a.rs")] {
        let outside = refusal(&session, file, cx).await;
        assert!(
            outside.contains("is outside this session's project"),
            "{outside}"
        );
        assert!(outside.contains(path!("/project")), "{outside}");
    }

    drop(project);
    cx.run_until_parked();
    let closed = refusal(&session, path!("/project/main.rs"), cx).await;
    assert!(closed.contains("no longer open"), "{closed}");
}

#[gpui::test]
async fn a_submodule_and_a_repository_below_the_project_belong_to_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    repository(&fixture, path!("/folder/repo")).await;
    fixture
        .fs
        .insert_tree(
            path!("/folder/repo"),
            json!({
                ".git": { "modules": { "library": {} } },
                "library": { ".git": "gitdir: ../.git/modules/library", "lib.rs": "" },
            }),
        )
        .await;
    for root in [path!("/folder/repo"), path!("/folder")] {
        let project = fixture.open(&[root], cx).await;
        let session = fixture.session(&project);
        for file in [
            path!("/folder/repo/library/lib.rs"),
            path!("/folder/repo/main.rs"),
        ] {
            let place = place(&session, file, cx).await.unwrap();
            assert_eq!(place.project, project, "{file} in {root}");
        }
    }
}

#[gpui::test]
async fn a_worktree_below_a_folder_with_several_repositories_is_found(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    repository(&fixture, path!("/folder/repo")).await;
    let inside = path!("/folder/repo/.claude/worktrees/feature");
    add_worktree(&fixture, path!("/folder/repo"), "feature", inside).await;
    let beside = path!("/folder/beside");
    add_worktree(&fixture, path!("/folder/repo"), "beside", beside).await;
    let project = fixture.open(&[path!("/folder")], cx).await;
    let session = fixture.session(&project);

    let file = path!("/folder/repo/.claude/worktrees/feature/main.rs");
    let place_inside = place(&session, file, cx).await.unwrap();
    assert_ne!(place_inside.project, project);
    let place_beside = place(&session, path!("/folder/beside/main.rs"), cx)
        .await
        .unwrap();
    assert_eq!(place_beside.project, project);
}

#[gpui::test]
async fn loaded_projects_are_shared_and_close_after_a_while(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    repository(&fixture, path!("/repo")).await;
    add_worktree(&fixture, path!("/repo"), "feature", path!("/feature")).await;
    let project = fixture.open(&[path!("/repo")], cx).await;
    let session = fixture.session(&project);

    let first = place(&session, path!("/feature/main.rs"), cx)
        .await
        .unwrap();
    let second = place(&session, path!("/feature/main.rs"), cx)
        .await
        .unwrap();
    assert_eq!(first.project, second.project);
    let loaded = first.project.downgrade();
    drop(first);
    // A call in progress keeps its project, however long it takes.
    wait(IDLE_TIME * 2, cx);
    assert!(loaded.upgrade().is_some());

    drop(second);
    wait(IDLE_TIME - Duration::from_secs(1), cx);
    assert!(loaded.upgrade().is_some());
    wait(Duration::from_secs(2), cx);
    assert!(loaded.upgrade().is_none());
}

#[gpui::test]
async fn the_project_that_is_idle_longest_makes_room(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    repository(&fixture, path!("/repo")).await;
    for (name, folder) in [
        ("one", path!("/one")),
        ("two", path!("/two")),
        ("three", path!("/three")),
    ] {
        add_worktree(&fixture, path!("/repo"), name, folder).await;
    }
    let project = fixture.open(&[path!("/repo")], cx).await;
    let session = fixture.session(&project);

    let one = place(&session, path!("/one/main.rs"), cx).await.unwrap();
    let two = place(&session, path!("/two/main.rs"), cx).await.unwrap();
    let refusal = refusal(&session, path!("/three/main.rs"), cx).await;
    assert!(refusal.contains("use them right now"), "{refusal}");

    let (weak_one, weak_two) = (one.project.downgrade(), two.project.downgrade());
    drop(two);
    wait(Duration::from_secs(5), cx);
    drop(one);
    wait(Duration::from_secs(5), cx);
    let three = place(&session, path!("/three/main.rs"), cx).await.unwrap();
    cx.run_until_parked();
    assert!(weak_one.upgrade().is_some());
    assert!(weak_two.upgrade().is_none());
    assert_eq!(text(&three, cx).await, "fn worktree() {}\n");
}

#[gpui::test]
async fn a_loaded_project_ends_when_its_worktree_is_deleted(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    repository(&fixture, path!("/repo")).await;
    add_worktree(&fixture, path!("/repo"), "feature", path!("/feature")).await;
    let project = fixture.open(&[path!("/repo")], cx).await;
    let session = fixture.session(&project);
    let _servers = fixture.rust_server(FakeLspAdapter {
        capabilities: capabilities(),
        ..Default::default()
    });
    let (loaded, buffer) = {
        let place = place(&session, path!("/feature/main.rs"), cx)
            .await
            .unwrap();
        let file = OpenFile::open(place, &mut cx.to_async()).await.unwrap();
        cx.run_until_parked();
        (file.place.project.downgrade(), file.buffer.downgrade())
    };
    wait(Duration::from_secs(30), cx);
    assert!(loaded.upgrade().is_some());
    assert!(buffer.upgrade().is_some(), "the file is kept open");
    fixture
        .fs
        .remove_file(
            Path::new(path!("/feature/.git")),
            fs::RemoveOptions::default(),
        )
        .await
        .unwrap();
    wait(Duration::from_secs(2), cx);
    assert!(loaded.upgrade().is_none());
    // A file would hold the worktree, which watches its folder.
    assert!(buffer.upgrade().is_none());
}

#[gpui::test]
async fn an_untrusted_project_is_refused_until_the_user_trusts_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    cx.update(|cx| trusted_worktrees::init(Default::default(), cx));
    repository(&fixture, path!("/repo")).await;
    add_worktree(&fixture, path!("/repo"), "feature", path!("/feature")).await;
    let project = fixture.open(&[path!("/repo")], cx).await;
    let session = fixture.session(&project);
    for file in [path!("/repo/main.rs"), path!("/feature/main.rs")] {
        assert_eq!(refusal(&session, file, cx).await, NOT_TRUSTED);
    }

    cx.update(|cx| {
        let worktree_store = project.read(cx).worktree_store();
        let paths = project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| PathTrust::Worktree(worktree.read(cx).id()))
            .collect::<HashSet<_>>();
        let trusted = TrustedWorktrees::try_get_global(cx).unwrap();
        trusted.update(cx, |trusted, cx| trusted.trust(&worktree_store, paths, cx));
    });
    let own = place(&session, path!("/repo/main.rs"), cx).await.unwrap();
    assert_eq!(own.project, project);
    // The worktree that Feather loads for the session is trusted like its source.
    let loaded = place(&session, path!("/feature/main.rs"), cx)
        .await
        .unwrap();
    let is_restricted = cx.update(|cx| {
        TrustedWorktrees::has_restricted_worktrees(&loaded.project.read(cx).worktree_store(), cx)
    });
    assert!(!is_restricted);
    // Nobody trusted the folder itself, so nothing about it may be saved.
    let saved = Rc::new(RefCell::new(None));
    cx.update(|cx| {
        let saved = saved.clone();
        let trusted = TrustedWorktrees::try_get_global(cx).unwrap();
        trusted.update(cx, |trusted, cx| {
            trusted.schedule_serialization(cx, move |paths, _| {
                saved.replace(Some(paths));
                gpui::Task::ready(())
            })
        });
    });
    let saved = saved.take().unwrap();
    let saved = saved.values().flatten().collect::<Vec<_>>();
    assert_eq!(saved, [Path::new(path!("/repo"))]);

    // Another project that shows the worktree is judged by its own trust.
    let shown = fixture.open(&[path!("/feature")], cx).await;
    let app_state = fixture.app_state.clone();
    let (_workspace, cx) =
        cx.add_window_view(move |window, cx| Workspace::new(None, shown, app_state, window, cx));
    assert_eq!(
        refusal(&session, path!("/feature/main.rs"), cx).await,
        NOT_TRUSTED
    );
}

#[cfg(windows)]
#[gpui::test]
async fn a_path_on_the_network_is_refused_before_a_look_at_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (_project, session) = fixture.rust_project(cx).await;
    for path in [
        r"\\other\share\main.rs",
        "//other/share/main.rs",
        r"/\other\share\main.rs",
        r"\\?\UNC\other\share\main.rs",
        r"\\.\pipe\name",
        r"\\?\GLOBALROOT\Device\name",
    ] {
        // A look would say that the file does not exist.
        let refusal = refusal(&session, path, cx).await;
        assert!(
            refusal.contains("on the network or on a device"),
            "{refusal}"
        );
    }
    let missing = refusal(&session, r"C:\project\missing.rs", cx).await;
    assert!(missing.contains("does not exist"), "{missing}");
}

#[cfg(windows)]
#[test]
fn a_project_on_the_network_is_known_by_its_text() {
    let root = Path::new(r"\\other\share\project");
    for path in [
        r"\\other\share\project\src\main.rs",
        "//OTHER/share/project/main.rs",
        r"\\other\share\project",
    ] {
        assert!(reads_as_below(Path::new(path), root), "{path}");
    }
    for path in [
        r"\\third\share\project\main.rs",
        r"\\other\share\project2\main.rs",
        r"\\other\share\project\..\main.rs",
    ] {
        assert!(!reads_as_below(Path::new(path), root), "{path}");
    }
}

#[cfg(windows)]
#[test]
fn a_file_of_git_leads_to_no_other_computer() {
    let folder = Path::new(r"C:\project");
    for text in [
        r"\\other\share\.git",
        "//other/share/.git",
        r"\\.\pipe\name",
    ] {
        assert_eq!(path_in_git_file(folder, text), None, "{text}");
    }
    assert!(path_in_git_file(folder, "../repo/.git/worktrees/a\n").is_some());
    let shared = Path::new(r"\\other\share\project");
    assert!(path_in_git_file(shared, r"\\other\share\repo\.git").is_some());
    assert!(path_in_git_file(shared, r"\\third\share\repo\.git").is_none());
}
