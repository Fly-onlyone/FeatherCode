use super::*;
use crate::commit_panel::{
    AfterCommit,
    tests::{
        file_names, init_test, numbered_lines, open_panel, read, repository_with, run_git,
        wait_for, write,
    },
};
use gpui::{TestAppContext, VisualTestContext};
use pretty_assertions::assert_eq;

fn shown_diff(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<CommitDiff> {
    workspace.read_with(cx, |workspace, cx| {
        commit_diff_tab(workspace, cx).expect("a tab with the differences")
    })
}

#[track_caller]
fn show_file(
    workspace: &Entity<Workspace>,
    panel: &Entity<CommitPanel>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Entity<CommitDiff> {
    panel.update_in(cx, |panel, window, cx| {
        let path = panel
            .files_in_order(cx)
            .into_iter()
            .find(|path| path.ends_with(name))
            .unwrap();
        panel.show_file(&path, true, window, cx);
    });
    wait_for_file(workspace, panel, name, cx)
}

#[track_caller]
fn wait_for_file(
    workspace: &Entity<Workspace>,
    panel: &Entity<CommitPanel>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Entity<CommitDiff> {
    wait_for(panel, cx, "the differences", |panel, cx| {
        let Some(tab) = commit_diff_tab(workspace.read(cx), cx) else {
            return false;
        };
        let path = tab.read(cx).path();
        path.ends_with(name) && !panel.changes.read(cx).is_loading_lines(path)
    });
    let count = workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<CommitDiff>(cx).count()
    });
    assert_eq!(count, 1);
    shown_diff(workspace, cx)
}

fn toggle_line(diff: &Entity<CommitDiff>, line: u32, cx: &mut VisualTestContext) {
    put_caret(diff, line, cx);
    diff.update_in(cx, |diff, window, cx| {
        diff.toggle_lines(&ToggleLinesIncluded, window, cx)
    });
}

fn toggle_chunk(diff: &Entity<CommitDiff>, line: u32, cx: &mut VisualTestContext) {
    put_caret(diff, line, cx);
    diff.update_in(cx, |diff, window, cx| {
        diff.toggle_chunk(&ToggleChunkIncluded, window, cx)
    });
}

/// Puts the caret into a line of the file, counted from one.
fn put_caret(diff: &Entity<CommitDiff>, line: u32, cx: &mut VisualTestContext) {
    diff.update_in(cx, |diff, window, cx| {
        let buffer_id = diff.buffer().read(cx).remote_id();
        let editor = diff.editor().read(cx).rhs_editor().clone();
        editor.update(cx, |editor, cx| {
            let snapshot = editor.snapshot(window, cx);
            let row = snapshot
                .buffer_snapshot()
                .row_infos(MultiBufferRow(0))
                .find(|row| row.buffer_id == Some(buffer_id) && row.buffer_row == Some(line - 1))
                .and_then(|row| row.multibuffer_row)
                .expect("the line is shown");
            let position = Point::new(row.0, 0);
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([position..position])
            });
        });
    });
}

fn chunk_ticks(
    diff: &Entity<CommitDiff>,
    panel: &Entity<CommitPanel>,
    cx: &mut VisualTestContext,
) -> Vec<ToggleState> {
    let path = diff.read_with(cx, |diff, _| diff.path().to_string());
    panel.read_with(cx, |panel, cx| {
        let changes = panel.changes.read(cx);
        (0..changes.hunks(&path).map_or(0, |hunks| hunks.hunks.len()))
            .map(|index| changes.tick_of_hunk(&path, index))
            .collect()
    })
}

#[gpui::test]
async fn a_line_that_is_ticked_in_the_diff_is_committed_alone(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("lines.txt", &numbered_lines(20))]);
    let root = directory.path();
    let changed = numbered_lines(20)
        .replace("line 2\nline 3\n", "changed 2\nchanged 3\n")
        .replace("line 12\n", "changed 12\n");
    // Another tool has staged a file, and the version of this one before the last edit.
    write(
        root,
        "lines.txt",
        &numbered_lines(20).replace("line 2\n", "staged 2\n"),
    );
    write(root, "staged.txt", "staged\n");
    run_git(root, &["add", "--all"]);
    write(root, "lines.txt", &changed);
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["lines.txt", "staged.txt"]
    });
    let index = run_git(root, &["ls-files", "--stage"]);

    let diff = show_file(&workspace, &panel, "lines.txt", cx);
    toggle_line(&diff, 2, cx);
    assert_eq!(
        chunk_ticks(&diff, &panel, cx),
        [ToggleState::Indeterminate, ToggleState::Unselected]
    );
    // The line of the last commit that this one takes the place of.
    let path = diff.read_with(cx, |diff, _| diff.path().to_string());
    panel.update(cx, |panel, cx| {
        panel.changes.update(cx, |changes, cx| {
            assert_eq!(
                changes.is_line_ticked(&path, ChangedLine::New(1)),
                Some(true)
            );
            changes.set_line_ticked(&path, ChangedLine::Old(1), true, cx);
        });
    });
    assert_eq!(run_git(root, &["ls-files", "--stage"]), index);

    panel.update_in(cx, |panel, window, cx| {
        panel.editor.update(cx, |editor, cx| {
            editor.set_text("One line", window, cx);
        });
        panel.commit_ticked(AfterCommit::Nothing, window, cx);
    });
    wait_for(&panel, cx, "the commit", |panel, _| {
        panel.busy.is_none() && panel.notice.is_some()
    });
    assert_eq!(
        run_git(root, &["show", "HEAD:lines.txt"]),
        numbered_lines(20)
            .replace("line 2\n", "changed 2\n")
            .trim_end()
    );
    assert_eq!(read(root, "lines.txt"), changed);
    assert_eq!(
        run_git(root, &["diff", "--cached", "--name-only"]),
        "staged.txt"
    );
}

#[gpui::test]
async fn an_edit_in_the_diff_keeps_the_other_ticks(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("lines.txt", &numbered_lines(20)), ("other.txt", "one\n")]);
    let root = directory.path();
    let changed = numbered_lines(20)
        .replace("line 2\n", "same\n")
        .replace("line 12\n", "same\n");
    write(root, "lines.txt", &changed);
    write(root, "other.txt", "two\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["lines.txt", "other.txt"]
    });
    let diff = show_file(&workspace, &panel, "lines.txt", cx);
    toggle_chunk(&diff, 12, cx);
    let only_second = [ToggleState::Unselected, ToggleState::Selected];
    assert_eq!(chunk_ticks(&diff, &panel, cx), only_second);

    // A new first line moves both chunks, and the first chunk gets another text.
    let buffer = diff.read_with(cx, |diff, _| diff.buffer().clone());
    buffer.update(cx, |buffer, cx| {
        buffer.edit(
            [
                (Point::new(0, 0)..Point::new(0, 0), "new line\n"),
                (Point::new(1, 0)..Point::new(1, 4), "edited"),
            ],
            None,
            cx,
        );
    });
    cx.run_until_parked();
    diff.read_with(cx, |diff, cx| {
        let buffer = diff.buffer().read(cx);
        assert_eq!(saved_row(buffer, 0), None);
        assert_eq!(saved_row(buffer, 2), None);
        assert_eq!(saved_row(buffer, 12), Some(11));
    });
    // The second chunk can be ticked although the file is not saved.
    toggle_chunk(&diff, 13, cx);
    assert_eq!(
        chunk_ticks(&diff, &panel, cx),
        [ToggleState::Unselected, ToggleState::Unselected]
    );
    toggle_chunk(&diff, 13, cx);
    assert_eq!(chunk_ticks(&diff, &panel, cx), only_second);

    // Showing another file saves this one first.
    show_file(&workspace, &panel, "other.txt", cx);
    assert_eq!(
        read(root, "lines.txt"),
        format!("new line\n{}", changed.replacen("same", "edited", 1))
    );
    let diff = show_file(&workspace, &panel, "lines.txt", cx);
    wait_for(&panel, cx, "the new lines", |panel, cx| {
        let changes = panel.changes.read(cx);
        let path = diff.read(cx).path();
        changes
            .hunks(path)
            .is_some_and(|hunks| hunks.hunks.len() == 3)
    });
    // Two chunks had the same text, and still the right one has kept its tick.
    assert_eq!(
        chunk_ticks(&diff, &panel, cx),
        [
            ToggleState::Unselected,
            ToggleState::Unselected,
            ToggleState::Selected
        ]
    );
}

#[gpui::test]
async fn the_last_difference_leads_to_the_next_file(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[
        ("a.txt", &numbered_lines(20)),
        ("b.txt", &numbered_lines(5)),
    ]);
    let root = directory.path();
    write(
        root,
        "a.txt",
        &numbered_lines(20)
            .replace("line 2\n", "changed\n")
            .replace("line 12\n", "changed\n"),
    );
    write(root, "b.txt", &numbered_lines(5).replace("3", "three"));
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt", "b.txt"]
    });
    let diff = show_file(&workspace, &panel, "a.txt", cx);
    cx.run_until_parked();

    // The tab opens at the first difference.
    cx.simulate_keystrokes("f7");
    diff.read_with(cx, |diff, _| assert_eq!(diff.hint(), None));
    cx.simulate_keystrokes("f7");
    diff.read_with(cx, |diff, _| {
        assert_eq!(diff.hint(), Some("Press again to go to the next file"));
    });
    cx.simulate_keystrokes("f7");
    wait_for_file(&workspace, &panel, "b.txt", cx);
    cx.simulate_keystrokes("alt-shift-left");
    let diff = wait_for_file(&workspace, &panel, "a.txt", cx);
    cx.simulate_keystrokes("shift-f7");
    diff.read_with(cx, |diff, _| {
        assert_eq!(diff.hint(), Some("This is the first difference"));
    });
}

#[gpui::test]
async fn whitespace_is_left_out_of_the_diff_but_not_of_the_changes(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", &numbered_lines(20))]);
    let root = directory.path();
    write(
        root,
        "a.txt",
        &numbered_lines(20)
            .replace("line 2\n", "  line  2\n")
            .replace("line 12\n", "changed\n"),
    );
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    let diff = show_file(&workspace, &panel, "a.txt", cx);
    diff.read_with(cx, |diff, cx| assert_eq!(diff.difference_count(cx), 2));
    diff.update_in(cx, |diff, window, cx| diff.ignore_whitespace(window, cx));
    wait_for(&panel, cx, "the shorter diff", |_, cx| {
        commit_diff_tab(workspace.read(cx), cx)
            .is_some_and(|diff| diff.read(cx).difference_count(cx) == 1)
    });
    let diff = shown_diff(&workspace, cx);
    assert_eq!(chunk_ticks(&diff, &panel, cx).len(), 2);
}
