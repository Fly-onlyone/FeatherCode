use super::*;
use crate::test_support::{
    diverged, init_test, open_merge_window, open_workspace, read, run_git, run_into_conflict,
    show_dialog, wait_for, wait_until_closed, write,
};
use editor::actions::{Redo, Undo};
use gpui::{TestAppContext, VisualTestContext};
use pretty_assertions::assert_eq;

const BASE: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
const MAIN: &str = "1\nmain 2\n3\n4\nmain 5\n6\n7\n8\n9\n";
const TOPIC: &str = "1\n2\n3\n4\ntopic 5\n6\n7\ntopic 8\n9\n";

#[track_caller]
fn update<R>(
    merge: &WindowHandle<MergeWindow>,
    cx: &mut VisualTestContext,
    update: impl FnOnce(&mut MergeWindow, &mut Window, &mut Context<MergeWindow>) -> R,
) -> R {
    let result = merge.update(cx, update).unwrap();
    cx.run_until_parked();
    result
}

#[track_caller]
fn text(merge: &WindowHandle<MergeWindow>, cx: &mut VisualTestContext) -> String {
    update(merge, cx, |this, _, cx| this.result_text(cx))
}

#[track_caller]
fn undo(merge: &WindowHandle<MergeWindow>, cx: &mut VisualTestContext) {
    update(merge, cx, |this, window, cx| {
        this.result()
            .clone()
            .update(cx, |editor, cx| editor.undo(&Undo, window, cx));
    });
}

#[track_caller]
fn redo(merge: &WindowHandle<MergeWindow>, cx: &mut VisualTestContext) {
    update(merge, cx, |this, window, cx| {
        this.result()
            .clone()
            .update(cx, |editor, cx| editor.redo(&Redo, window, cx));
    });
}

#[track_caller]
fn counts(merge: &WindowHandle<MergeWindow>, cx: &mut VisualTestContext) -> (usize, usize) {
    update(merge, cx, |this, _, _| this.open_counts())
}

#[gpui::test]
async fn changes_go_into_the_result_and_the_file_is_resolved(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[("file.txt", [Some(BASE), Some(MAIN), Some(TOPIC)])]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);

    update(&merge, cx, |this, _, cx| {
        assert_eq!(this.target.yours_title, "Your version, branch main");
        assert_eq!(this.target.theirs_title, "Changes from topic");
        assert_eq!(this.panes[LEFT].read(cx).text(cx), MAIN);
        assert_eq!(this.panes[RIGHT].read(cx).text(cx), TOPIC);
        assert!(this.panes[LEFT].read(cx).read_only(cx));
        assert!(!this.panes[RESULT].read(cx).read_only(cx));
        assert!(!this.is_modified(cx));
    });
    assert_eq!(text(&merge, cx), BASE);
    assert_eq!(counts(&merge, cx), (2, 1));

    update(&merge, cx, |this, window, cx| {
        this.apply_non_conflicting(None, window, cx);
    });
    assert_eq!(text(&merge, cx), "1\nmain 2\n3\n4\n5\n6\n7\ntopic 8\n9\n");
    assert_eq!(counts(&merge, cx), (0, 1));

    update(&merge, cx, |this, window, cx| {
        this.accept(1, Side::Left, false, window, cx);
    });
    assert_eq!(counts(&merge, cx), (0, 1));
    update(&merge, cx, |this, window, cx| {
        this.accept(1, Side::Right, false, window, cx);
    });
    let merged = "1\nmain 2\n3\n4\nmain 5\ntopic 5\n6\n7\ntopic 8\n9\n";
    assert_eq!(text(&merge, cx), merged);
    assert_eq!(counts(&merge, cx), (0, 0));

    update(&merge, cx, |this, window, cx| {
        this.apply(&Apply, window, cx)
    });
    wait_until_closed(cx);
    assert_eq!(read(root, "file.txt"), merged);
    assert_eq!(run_git(root, &["ls-files", "--unmerged"]), "");
    wait_for(cx, "the end of the list", |cx| {
        dialog.read_with(cx, |dialog, _| dialog.is_resolved().then_some(()))
    });
}

#[gpui::test]
async fn undo_brings_the_open_changes_back(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[("file.txt", [Some(BASE), Some(MAIN), Some(TOPIC)])]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);

    update(&merge, cx, |this, window, cx| {
        this.accept(0, Side::Left, false, window, cx);
    });
    let accepted = text(&merge, cx);
    assert_eq!(accepted, BASE.replace("2\n", "main 2\n"));
    update(&merge, cx, |this, window, cx| {
        this.ignore(1, Side::Left, window, cx);
        this.ignore(1, Side::Right, window, cx);
    });
    assert_eq!(text(&merge, cx), accepted);
    assert_eq!(counts(&merge, cx), (1, 0));

    undo(&merge, cx);
    assert_eq!(counts(&merge, cx), (1, 1));
    undo(&merge, cx);
    assert_eq!(text(&merge, cx), accepted);
    assert_eq!(counts(&merge, cx), (1, 1));
    undo(&merge, cx);
    assert_eq!(text(&merge, cx), BASE);
    assert_eq!(counts(&merge, cx), (2, 1));
    update(&merge, cx, |this, _, cx| assert!(!this.is_modified(cx)));

    redo(&merge, cx);
    assert_eq!(text(&merge, cx), accepted);
    assert_eq!(counts(&merge, cx), (1, 1));
    redo(&merge, cx);
    redo(&merge, cx);
    assert_eq!(counts(&merge, cx), (1, 0));
}

#[gpui::test]
async fn own_text_stays_beside_the_accepted_changes(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[("file.txt", [Some(BASE), Some(MAIN), Some(TOPIC)])]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);

    update(&merge, cx, |this, _, cx| {
        this.result().clone().update(cx, |editor, cx| {
            editor.buffer().clone().update(cx, |buffer, cx| {
                buffer.edit(
                    [(Point::new(0, 0)..Point::new(0, 0), "own\nlines\n")],
                    None,
                    cx,
                );
            });
        });
    });
    update(&merge, cx, |this, window, cx| {
        this.apply_non_conflicting(Some(Side::Right), window, cx);
        this.accept(1, Side::Right, true, window, cx);
    });
    assert_eq!(
        text(&merge, cx),
        "own\nlines\n1\n2\n3\n4\ntopic 5\n6\n7\ntopic 8\n9\n"
    );
    assert_eq!(counts(&merge, cx), (1, 0));
    update(&merge, cx, |this, _, cx| {
        assert_eq!(this.rows(0, cx), Some([1..2, 3..4, 1..2]));
        assert_eq!(this.rows(1, cx), Some([4..5, 6..7, 4..5]));
    });
}

#[gpui::test]
async fn keys_act_on_the_change_at_the_cursor(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[("file.txt", [Some(BASE), Some(MAIN), Some(TOPIC)])]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);

    let mut merge_cx = VisualTestContext::from_window(merge.into(), cx);
    merge_cx.simulate_keystrokes("ctrl-alt-r");
    assert_eq!(counts(&merge, cx), (1, 1));
    merge_cx.simulate_keystrokes("f7 ctrl-alt-a");
    assert_eq!(text(&merge, cx), "1\nmain 2\n3\n4\ntopic 5\n6\n7\n8\n9\n");
    merge_cx.simulate_keystrokes("ctrl-alt-shift-r");
    assert_eq!(counts(&merge, cx), (1, 0));
}

#[gpui::test]
async fn a_cancelled_merge_changes_nothing(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[("file.txt", [Some(BASE), Some(MAIN), Some(TOPIC)])]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let file = read(root, "file.txt");
    let index = run_git(root, &["ls-files", "--stage"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);
    update(&merge, cx, |this, window, cx| {
        this.apply_non_conflicting(None, window, cx);
    });

    update(&merge, cx, |this, window, cx| {
        this.cancel(&Cancel, window, cx)
    });
    cx.simulate_prompt_answer("Continue Merge");
    cx.run_until_parked();
    assert_eq!(counts(&merge, cx), (0, 1));

    update(&merge, cx, |this, window, cx| {
        this.cancel(&Cancel, window, cx)
    });
    cx.simulate_prompt_answer("Exit Without Applying");
    wait_until_closed(cx);
    assert_eq!(read(root, "file.txt"), file);
    assert_eq!(run_git(root, &["ls-files", "--stage"]), index);
}

#[gpui::test]
async fn open_conflicts_are_asked_about_before_they_are_applied(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[("file.txt", [Some(BASE), Some(MAIN), Some(TOPIC)])]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);

    update(&merge, cx, |this, window, cx| {
        this.apply(&Apply, window, cx)
    });
    let (title, detail) = cx.pending_prompt().unwrap();
    assert_eq!(title, "Apply Changes");
    assert!(
        detail.starts_with("There are 2 changes and one conflict left unprocessed."),
        "{detail}"
    );
    cx.simulate_prompt_answer("Continue Merge");
    cx.run_until_parked();
    assert_eq!(counts(&merge, cx), (2, 1));
    assert!(read(root, "file.txt").contains("<<<<<<<"));

    update(&merge, cx, |this, window, cx| {
        this.apply(&Apply, window, cx)
    });
    cx.simulate_prompt_answer("Apply Changes and Mark Resolved");
    wait_until_closed(cx);
    assert_eq!(read(root, "file.txt"), BASE);
    assert_eq!(run_git(root, &["ls-files", "--unmerged"]), "");
}

#[gpui::test]
async fn a_file_that_changed_meanwhile_is_not_overwritten(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[("file.txt", [Some(BASE), Some(MAIN), Some(TOPIC)])]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);
    update(&merge, cx, |this, window, cx| {
        this.apply_non_conflicting(None, window, cx);
        this.accept(1, Side::Left, true, window, cx);
    });

    write(root, "file.txt", "written elsewhere\n");
    update(&merge, cx, |this, window, cx| {
        this.apply(&Apply, window, cx)
    });
    wait_for(cx, "the question", |cx| {
        cx.has_pending_prompt().then_some(())
    });
    assert_eq!(read(root, "file.txt"), "written elsewhere\n");
    cx.simulate_prompt_answer("Continue Merge");
    cx.run_until_parked();
    assert_eq!(read(root, "file.txt"), "written elsewhere\n");
    assert_ne!(run_git(root, &["ls-files", "--unmerged"]), "");

    run_git(root, &["merge", "--abort"]);
    update(&merge, cx, |this, window, cx| {
        this.apply(&Apply, window, cx)
    });
    wait_for(cx, "the reason", |cx| {
        update(&merge, cx, |this, _, _| this.problem.clone())
    });
    assert_eq!(read(root, "file.txt"), MAIN);
}

#[gpui::test]
async fn the_file_keeps_its_line_separators(cx: &mut TestAppContext) {
    init_test(cx);
    let windows = |text: &str| text.replace('\n', "\r\n");
    let (base, main, topic) = (windows(BASE), windows(MAIN), windows(TOPIC));
    let directory = diverged(&[(
        "file.txt",
        [
            Some(base.as_str()),
            Some(main.as_str()),
            Some(topic.as_str()),
        ],
    )]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);
    update(&merge, cx, |this, window, cx| {
        this.apply_non_conflicting(None, window, cx);
        this.accept(1, Side::Right, true, window, cx);
        this.apply(&Apply, window, cx);
    });
    wait_until_closed(cx);
    assert_eq!(
        read(root, "file.txt"),
        windows("1\nmain 2\n3\n4\ntopic 5\n6\n7\ntopic 8\n9\n")
    );
}

#[gpui::test]
async fn simple_conflicts_are_joined_and_ignored_whitespace_is_no_conflict(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let directory = diverged(&[(
        "file.txt",
        [
            Some("fn run(first: u32) -> u32\n\nlet a = 1;\n"),
            Some("pub fn run(first: u32) -> u32\n\n    let a = 1;\n"),
            Some("fn run(first: u32) -> u64\n\nlet a = 2;\n"),
        ],
    )]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);
    assert_eq!(counts(&merge, cx), (0, 2));

    update(&merge, cx, |this, _, cx| {
        this.ignored = IgnoredWhitespace::Trimmed;
        this.show_chunks(cx);
    });
    assert_eq!(counts(&merge, cx), (1, 1));
    update(&merge, cx, |this, window, cx| {
        this.resolve_simple_conflicts(&ResolveSimpleConflicts, window, cx);
    });
    assert_eq!(counts(&merge, cx), (1, 0));
    assert_eq!(
        text(&merge, cx),
        "pub fn run(first: u32) -> u64\n\nlet a = 1;\n"
    );
}

#[gpui::test]
async fn files_that_both_sides_added_start_with_their_common_lines(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[(
        "new.txt",
        [
            None,
            Some("title\nmain\nend\n"),
            Some("title\ntopic\nend\n"),
        ],
    )]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let dialog = show_dialog(&workspace, cx);
    let merge = open_merge_window(&dialog, cx);
    assert_eq!(text(&merge, cx), "title\nend\n");
    assert_eq!(counts(&merge, cx), (0, 1));

    update(&merge, cx, |this, window, cx| {
        this.accept(0, Side::Left, false, window, cx);
        this.accept(0, Side::Right, false, window, cx);
    });
    assert_eq!(text(&merge, cx), "title\nmain\ntopic\nend\n");
}

#[test]
fn counts_read_like_a_sentence() {
    assert_eq!(count_label(2, 1), "2 changes. 1 conflict");
    assert_eq!(count_label(0, 0), "No changes. No conflicts");
    assert_eq!(count_sentence(1, 2), "There is one change and 2 conflicts");
    assert_eq!(count_sentence(0, 1), "There is one conflict");
    assert_eq!(count_sentence(3, 0), "There are 3 changes");
}
