use super::*;
use pretty_assertions::assert_eq;
use zed_actions::feather_history::{KeepUndoneCommit, WriteCommitMessage};

#[gpui::test]
async fn the_stash_tab_lists_the_stashes(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "base\n")]);
    let root = directory.path();
    write(root, "a.txt", "changed\n");
    run_git(root, &["stash", "push", "--quiet", "--message", "work"]);
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the stash", |panel, cx| {
        panel.stash.read(cx).count() == 1
    });

    // The action that opened the stash picker leads to the tab.
    cx.dispatch_action(zed_actions::git::ViewStash);
    cx.run_until_parked();
    assert_eq!(panel.read_with(cx, |panel, _| panel.tab), PanelTab::Stash);
    workspace.update_in(cx, |_, window, cx| {
        assert!(panel.read(cx).stash.focus_handle(cx).is_focused(window));
    });
    cx.dispatch_action(ShowCommitTab);
    cx.run_until_parked();
    assert_eq!(panel.read_with(cx, |panel, _| panel.tab), PanelTab::Commit);
}

#[gpui::test]
async fn a_fixup_message_does_not_lose_the_one_that_was_there(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "base\n")]);
    let root = directory.path();
    write(root, "a.txt", "changed\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    panel.update_in(cx, |panel, window, cx| {
        panel.set_message("my draft", window, cx);
    });
    cx.dispatch_action(WriteCommitMessage {
        message: "fixup! base".into(),
        repository_id: 1,
        target: "0".repeat(40),
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.message(cx), "fixup! base");
        assert_eq!(panel.messages.history(), ["my draft"]);
        assert!(panel.changes.read(cx).has_ticks());
    });
}

#[gpui::test]
async fn the_changes_of_an_undone_commit_go_to_the_chosen_changelist(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "base\n"), ("b.txt", "base\n")]);
    let root = directory.path();
    write(root, "a.txt", "committed\n");
    run_git(root, &["commit", "--quiet", "--all", "-m", "second"]);
    write(root, "b.txt", "unsaved\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["b.txt"]
    });
    run_git(root, &["reset", "--quiet", "--soft", "HEAD~1"]);
    // The panel names files the way the project does.
    let path = panel.read_with(cx, |panel, cx| {
        panel.changes.read(cx).root().unwrap().join("a.txt")
    });
    cx.dispatch_action(KeepUndoneCommit {
        paths: vec![path],
        changelist: Some("Undone".into()),
        message: "second".into(),
    });
    let repository = workspace.read_with(cx, |workspace, cx| {
        workspace.project().read(cx).active_repository(cx).unwrap()
    });
    repository.update(cx, |repository, cx| repository.rescan(cx));
    for _ in 0..POLL_COUNT {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(100));
        let names = panel.read_with(cx, |panel, cx| names_in(panel, "Undone", cx));
        if names == ["a.txt"] {
            break;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    panel.read_with(cx, |panel, cx| {
        assert_eq!(names_in(panel, "Undone", cx), ["a.txt"]);
        let active = panel.changes.read(cx).lists().active().name.clone();
        assert_eq!(names_in(panel, &active, cx), ["b.txt"]);
        assert_eq!(panel.messages.draft("Undone"), Some("second"));
    });
}

fn names_in(panel: &CommitPanel, list: &str, cx: &App) -> Vec<String> {
    let changes = panel.changes.read(cx);
    let Some(list) = changes
        .lists()
        .lists()
        .iter()
        .find(|candidate| candidate.name == list)
    else {
        return Vec::new();
    };
    changes
        .files_in(&list.id)
        .filter_map(|file| file.path.rsplit('/').next().map(str::to_string))
        .collect()
}

#[gpui::test]
async fn nothing_is_committed_for_a_target_that_cannot_be_edited(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "base\n")]);
    let root = directory.path();
    write(root, "a.txt", "changed\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    let repository_id = panel.read_with(cx, |panel, cx| {
        let project = panel.project.read(cx);
        project.active_repository(cx).unwrap().read(cx).id
    });
    cx.dispatch_action(WriteCommitMessage {
        message: "fixup! base".into(),
        repository_id: repository_id.to_proto(),
        target: "0".repeat(40),
    });
    cx.run_until_parked();
    panel.update_in(cx, |panel, window, cx| {
        assert!(panel.fixup_target(cx).is_some());
        // With another first line it is an ordinary commit.
        panel.set_message("something else", window, cx);
        assert!(panel.fixup_target(cx).is_none());
        panel.commit_and_rebase(&CommitAndRebase, window, cx);
        assert_eq!(panel.busy, None);
        panel.set_message("fixup! base\n\nwith a body", window, cx);
        assert!(panel.fixup_target(cx).is_some());
        panel.commit_and_rebase(&CommitAndRebase, window, cx);
    });
    wait_for(&panel, cx, "the refusal", |panel, _| {
        panel.busy.is_none() && panel.notice.is_some()
    });
    panel.read_with(cx, |panel, cx| {
        let notice = panel.notice.as_ref().unwrap();
        assert!(notice.is_error);
        assert!(notice.text.starts_with("Nothing was committed."));
        assert_eq!(panel.message(cx), "fixup! base\n\nwith a body");
    });
    assert_eq!(run_git(root, &["log", "--format=%s"]), "base");
    assert_eq!(read(root, "a.txt"), "changed\n");
}
