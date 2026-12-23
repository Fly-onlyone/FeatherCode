use super::*;
use crate::feather_history::tests::{
    COMMITS, OpenProject, git, open, read, repository_with, wait_for, write,
};
use gpui::{TestAppContext, VisualTestContext};
use pretty_assertions::assert_eq;
use std::path::Path;

fn stash_file(root: &Path, content: &str, message: &str) {
    write(root, "one.txt", content);
    git(root, &["stash", "push", "--quiet", "--message", message]);
}

fn open_tab(project: &OpenProject, count: usize, cx: &mut VisualTestContext) -> Entity<StashTab> {
    let workspace = project.workspace.downgrade();
    let handle = project.project.clone();
    let tab = cx.update(|_, cx| cx.new(|cx| StashTab::new(handle, workspace, cx)));
    wait_for(cx, "the stashes", |cx| {
        tab.read_with(cx, |tab, _| tab.count() == count)
    });
    tab
}

#[gpui::test]
async fn test_a_stash_shows_its_files_and_is_popped(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    stash_file(root, "first\n", "first");
    stash_file(root, "second\n", "second");
    let (project, cx) = open(root, cx).await;
    let tab = open_tab(&project, 2, cx);
    assert_eq!(tab.read_with(cx, |tab, _| tab.texts()), ["second", "first"]);
    tab.update_in(cx, |tab, window, cx| {
        tab.select(1, cx);
        tab.expand_selected(&ExpandStash, window, cx);
    });
    wait_for(cx, "the files", |cx| {
        tab.read_with(cx, |tab, _| tab.texts()) == ["second", "first", "M one.txt"]
    });

    tab.update_in(cx, |tab, window, cx| tab.take_selected(true, window, cx));
    wait_for(cx, "the changes", |cx| {
        read(root, "one.txt") == "first\n" && tab.read_with(cx, |tab, _| tab.count() == 1)
    });
    assert_eq!(tab.read_with(cx, |tab, _| tab.texts()), ["second"]);
}

#[gpui::test]
async fn test_dropping_and_clearing_ask_first(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    for message in ["first", "second", "third"] {
        stash_file(root, &format!("{message}\n"), message);
    }
    let (project, cx) = open(root, cx).await;
    let tab = open_tab(&project, 3, cx);
    let stash_count = || git(root, &["stash", "list"]).lines().count();

    tab.update_in(cx, |tab, window, cx| {
        tab.select(1, cx);
        tab.drop_selected(&DropStash, window, cx);
    });
    wait_for(cx, "the question", |cx| cx.has_pending_prompt());
    let (_, detail) = cx.pending_prompt().unwrap();
    assert!(detail.contains("second"), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(stash_count(), 3);

    tab.update_in(cx, |tab, window, cx| {
        tab.drop_selected(&DropStash, window, cx);
    });
    wait_for(cx, "the question", |cx| cx.has_pending_prompt());
    cx.simulate_prompt_answer("Drop");
    wait_for(cx, "the shorter list", |cx| {
        tab.read_with(cx, |tab, _| tab.texts()) == ["third", "first"]
    });

    tab.update_in(cx, |tab, window, cx| tab.clear(&ClearStashes, window, cx));
    wait_for(cx, "the question", |cx| cx.has_pending_prompt());
    let (_, detail) = cx.pending_prompt().unwrap();
    assert!(detail.contains("2 stashes"), "{detail}");
    cx.simulate_prompt_answer("Clear");
    wait_for(cx, "the empty list", |cx| {
        tab.read_with(cx, |tab, _| tab.count() == 0)
    });
    assert_eq!(stash_count(), 0);
}

#[gpui::test]
async fn test_the_dialog_stashes_what_is_ticked(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    write(root, "one.txt", "changed\n");
    write(root, "unknown.txt", "unknown\n");
    let (project, cx) = open(root, cx).await;
    let open_dialog = |cx: &mut VisualTestContext| {
        project.workspace.update_in(cx, |workspace, window, cx| {
            open_stash_dialog(workspace, window, cx);
        });
        project.wait_for_modal::<StashDialog>(cx)
    };
    open_dialog(cx);
    cx.dispatch_action(Cancel);
    cx.run_until_parked();
    assert!(project.modal::<StashDialog>(cx).is_none());
    assert_eq!(git(root, &["stash", "list"]), "");

    let dialog = open_dialog(cx);
    cx.simulate_input("my work");
    dialog.update_in(cx, |dialog, window, cx| dialog.stash(window, cx));
    wait_for(cx, "the stash", |_| {
        git(root, &["stash", "list", "--format=%gs"]) == "On main: my work"
    });
    assert_eq!(read(root, "one.txt"), "one\n");
    // A file that Git does not know stays, because the box is not ticked.
    assert_eq!(read(root, "unknown.txt"), "unknown\n");
}
