use super::*;
use futures::FutureExt as _;
use git_ui::feather_update::{ShelvedChanges, UpdateShelf};
use pretty_assertions::assert_eq;

/// `main` with a commit that is only on the branch `incoming`.
fn repository_with_incoming(path: &str, content: &str) -> tempfile::TempDir {
    let directory = repository_with(&[("a.txt", "one\n"), ("b.txt", "one\n"), ("c.txt", "one\n")]);
    let root = directory.path();
    run_git(root, &["checkout", "--quiet", "-b", "incoming"]);
    write(root, path, content);
    run_git(root, &["add", "--all"]);
    run_git(root, &["commit", "--quiet", "-m", "theirs"]);
    run_git(root, &["checkout", "--quiet", "main"]);
    directory
}

/// Git and the file watcher answer in real time, and the timers of the program do not.
#[track_caller]
fn finished<R: Unpin + 'static>(mut task: Task<R>, cx: &mut VisualTestContext) -> R {
    for _ in 0..POLL_COUNT {
        cx.run_until_parked();
        if let Some(result) = (&mut task).now_or_never() {
            return result;
        }
        cx.executor().advance_clock(Duration::from_millis(100));
        std::thread::sleep(POLL_INTERVAL);
    }
    panic!("waited too long for the shelf");
}

#[track_caller]
fn shelve(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Result<Option<ShelvedChanges>> {
    let shelving = workspace.update(cx, |workspace, cx| {
        let repository = workspace.project().read(cx).active_repository(cx).unwrap();
        let shelf = *cx.global::<UpdateShelf>();
        (shelf.0)(repository, "Before the update".into(), workspace, cx)
    });
    finished(shelving, cx)
}

#[track_caller]
fn bring_back(shelved: ShelvedChanges, cx: &mut VisualTestContext) -> Option<String> {
    let restoring = cx.update(|_, cx| cx.spawn(async move |cx| shelved.bring_back(cx).await));
    finished(restoring, cx)
}

fn list_of(panel: &CommitPanel, name: &str, cx: &App) -> String {
    let changes = panel.changes.read(cx);
    changes
        .lists()
        .lists()
        .iter()
        .find(|list| {
            changes
                .files_in(&list.id)
                .any(|file| file.repo_path.as_unix_str() == name)
        })
        .map(|list| list.name.clone())
        .unwrap_or_default()
}

#[gpui::test]
async fn shelved_changes_come_back_as_they_were(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with_incoming("c.txt", "theirs\n");
    let root = directory.path();
    write(root, "a.txt", "edited\n");
    write(root, "b.txt", "staged\n");
    write(root, "added.txt", "added\n");
    run_git(root, &["add", "b.txt", "added.txt"]);
    write(root, "unversioned.txt", "stays\n");
    let status = run_git(root, &["status", "--porcelain"]);
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 4
    });
    let created = panel.update(cx, |panel, cx| {
        panel
            .changes
            .update(cx, |changes, cx| changes.create_list("Later".into(), cx))
    });
    created.await.unwrap();
    let moved = panel.update(cx, |panel, cx| {
        panel.changes.update(cx, |changes, cx| {
            let (path, from) = {
                let file = changes
                    .lists()
                    .lists()
                    .iter()
                    .flat_map(|list| changes.files_in(&list.id).map(move |file| (file, &list.id)))
                    .find(|(file, _)| file.repo_path.as_unix_str() == "a.txt")
                    .unwrap();
                (file.0.path.clone(), file.1.clone())
            };
            let to = changes
                .lists()
                .lists()
                .iter()
                .find(|list| list.name == "Later")
                .unwrap()
                .id
                .clone();
            changes.move_files(vec![path], &from, to, cx)
        })
    });
    moved.await.unwrap();

    let shelved = shelve(&workspace, cx).unwrap().unwrap();
    assert_eq!(
        run_git(root, &["status", "--porcelain"]),
        "?? unversioned.txt"
    );
    run_git(root, &["merge", "--quiet", "incoming"]);
    assert_eq!(bring_back(shelved, cx), None);

    assert_eq!(run_git(root, &["status", "--porcelain"]), status);
    assert_eq!(read(root, "a.txt"), "edited\n");
    assert_eq!(read(root, "b.txt"), "staged\n");
    assert_eq!(read(root, "added.txt"), "added\n");
    assert_eq!(read(root, "c.txt"), "theirs\n");
    wait_for(&panel, cx, "the changelist", |panel, cx| {
        list_of(panel, "a.txt", cx) == "Later"
    });
    panel.read_with(cx, |panel, cx| {
        let shelved = panel.changes.read(cx).shelved();
        assert!(shelved.iter().all(|list| list.is_unshelved));
    });
}

#[gpui::test]
async fn a_partly_staged_file_does_not_go_to_the_shelf(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n")]);
    let root = directory.path();
    write(root, "a.txt", "staged\n");
    run_git(root, &["add", "a.txt"]);
    write(root, "a.txt", "edited after that\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    let error = shelve(&workspace, cx).err().unwrap();
    assert!(error.to_string().contains("a.txt"), "{error}");
    assert_eq!(run_git(root, &["show", ":a.txt"]), "staged");
    assert_eq!(read(root, "a.txt"), "edited after that\n");
}

#[gpui::test]
async fn changes_without_a_place_wait_as_conflicts_and_on_the_shelf(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with_incoming("a.txt", "theirs\n");
    let root = directory.path();
    write(root, "a.txt", "mine\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    let shelved = shelve(&workspace, cx).unwrap().unwrap();
    run_git(root, &["merge", "--quiet", "incoming"]);
    let note = bring_back(shelved, cx).unwrap();
    assert!(note.contains("Before the update"), "{note}");
    assert_eq!(run_git(root, &["show", ":3:a.txt"]), "mine");
    panel.read_with(cx, |panel, cx| {
        assert!(!panel.changes.read(cx).shelved()[0].is_unshelved);
    });
}

#[gpui::test]
async fn every_kind_of_change_survives_an_update(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with_incoming("c.txt", "theirs\n");
    let root = directory.path();
    write(root, "renamed.txt", &numbered_lines(20));
    write(root, "deleted.txt", "gone\n");
    write(root, "windows.txt", "one\r\ntwo\r\n");
    run_git(root, &["add", "--all"]);
    run_git(root, &["commit", "--quiet", "-m", "more files"]);

    run_git(root, &["mv", "renamed.txt", "other.txt"]);
    std_fs::remove_file(root.join("deleted.txt")).unwrap();
    write(root, "windows.txt", "one\r\n2\r\nthree\r\n");
    write(root, "a.txt", "mixed\r\nline breaks\n");
    write(root, "added.txt", "added\n");
    run_git(root, &["add", "added.txt"]);
    write(root, ".git/info/exclude", ".idea/\n*.log\n");
    write(root, "ignored.log", "stays\n");
    let status = run_git(root, &["status", "--porcelain"]);
    // The files are checked out all the same.
    write(root, ".git/hooks/post-checkout", "#!/bin/sh\nexit 1\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 6
    });

    let shelved = shelve(&workspace, cx).unwrap().unwrap();
    assert_eq!(run_git(root, &["status", "--porcelain"]), "");
    assert_eq!(read(root, "windows.txt"), "one\r\ntwo\r\n");
    assert_eq!(read(root, "ignored.log"), "stays\n");
    run_git(root, &["merge", "--quiet", "--no-edit", "incoming"]);
    assert_eq!(bring_back(shelved, cx), None);

    assert_eq!(run_git(root, &["status", "--porcelain"]), status);
    assert_eq!(read(root, "other.txt"), numbered_lines(20));
    assert!(!root.join("renamed.txt").exists());
    assert!(!root.join("deleted.txt").exists());
    assert_eq!(read(root, "windows.txt"), "one\r\n2\r\nthree\r\n");
    assert_eq!(read(root, "a.txt"), "mixed\r\nline breaks\n");
    assert_eq!(read(root, "added.txt"), "added\n");
    assert_eq!(read(root, "c.txt"), "theirs\n");
}

#[gpui::test]
async fn a_file_that_comes_back_whole_does_not_undo_an_incoming_change(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with_incoming("a.txt", "theirs\n");
    let root = directory.path();
    // No patch can hold these line breaks, so the shelf has the whole file.
    write(root, "a.txt", "mixed\r\nline breaks\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    let shelved = shelve(&workspace, cx).unwrap().unwrap();
    run_git(root, &["merge", "--quiet", "incoming"]);
    let note = bring_back(shelved, cx).unwrap();
    assert!(note.contains("Before the update"), "{note}");
    assert_eq!(read(root, "a.txt"), "theirs\n");
    panel.read_with(cx, |panel, cx| {
        assert!(!panel.changes.read(cx).shelved()[0].is_unshelved);
    });
}

#[gpui::test]
async fn a_window_without_the_commit_window_uses_the_shelf_too(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with_incoming("c.txt", "theirs\n");
    let root = directory.path();
    write(root, "a.txt", "edited\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    let main_window = cx
        .update(|window, _| window.window_handle())
        .downcast::<MultiWorkspace>()
        .unwrap();
    let (_, side) = workspace::feather_side_windows::open_for_test(main_window, cx);
    let shelved = shelve(&side, cx).unwrap().unwrap();
    assert_eq!(read(root, "a.txt"), "one\n");
    run_git(root, &["merge", "--quiet", "incoming"]);
    assert_eq!(bring_back(shelved, cx), None);
    assert_eq!(read(root, "a.txt"), "edited\n");
}
