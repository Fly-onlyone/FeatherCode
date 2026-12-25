use super::*;
use crate::test_support::{
    active_repository, commit_all, dialog, diverged, init_test, open_workspace, read, run_git,
    run_into_conflict, show_dialog, start, wait_for, write,
};
use gpui::{
    Bounds, Modifiers, MouseUpEvent, TestAppContext, UpdateGlobal as _, VisualTestContext, point,
    size,
};
use pretty_assertions::assert_eq;

const FILES: &[(&str, [Option<&str>; 3])] = &[
    (
        "folder/a.txt",
        [Some("base\n"), Some("main\n"), Some("topic\n")],
    ),
    ("b.txt", [Some("base\n"), Some("main\n"), Some("topic\n")]),
    ("c.txt", [Some("base\n"), Some("main\n"), None]),
];

fn merge_topic() -> GitOperation {
    GitOperation::Merge {
        reference: "refs/heads/topic".into(),
    }
}

#[track_caller]
fn wait_until_idle(dialog: &Entity<ConflictsDialog>, count: usize, cx: &mut VisualTestContext) {
    wait_for(cx, "the dialog", |cx| {
        dialog.read_with(cx, |dialog, _| {
            (!dialog.is_busy() && dialog.file_names().len() == count).then_some(())
        })
    });
}

fn click(modifiers: Modifiers) -> ClickEvent {
    ClickEvent::Mouse(gpui::MouseClickEvent {
        up: MouseUpEvent {
            modifiers,
            ..MouseUpEvent::default()
        },
        ..gpui::MouseClickEvent::default()
    })
}

#[gpui::test]
async fn the_dialog_fits_a_small_window_at_a_large_zoom(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(FILES);
    let (workspace, cx) = open_workspace(directory.path(), cx).await;
    start(&workspace, merge_topic(), cx);
    wait_for(cx, "the dialog", |cx| dialog(&workspace, cx));
    cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| settings.theme.ide_zoom = Some(200));
        });
    });
    cx.simulate_resize(size(px(1024.), px(768.)));
    cx.run_until_parked();

    let window = Bounds::new(point(px(0.), px(0.)), size(px(1024.), px(768.)));
    for selector in ["conflicts-title", "conflicts-buttons"] {
        let bounds = cx.debug_bounds(selector).expect(selector);
        assert!(
            window.contains(&bounds.origin) && window.contains(&bounds.bottom_right()),
            "{selector} is at {bounds:?}"
        );
    }
}

#[gpui::test]
async fn the_dialog_opens_after_a_merge_with_conflicts(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(FILES);
    let root = directory.path();
    let (workspace, cx) = open_workspace(root, cx).await;
    start(&workspace, merge_topic(), cx);
    let conflicts = wait_for(cx, "the dialog", |cx| dialog(&workspace, cx));

    conflicts.read_with(cx, |dialog, _| {
        assert_eq!(dialog.file_names(), ["b.txt", "c.txt", "folder/a.txt"]);
        assert_eq!(
            dialog.column_title("Yours", |conflicts| &conflicts.yours),
            "Yours (main)"
        );
        assert_eq!(
            dialog.column_title("Theirs", |conflicts| &conflicts.theirs),
            "Theirs (topic)"
        );
        let file = &dialog.sources[0].conflicts.files[1];
        assert_eq!(file.change(ConflictSide::Yours), SideChange::Modified);
        assert_eq!(file.change(ConflictSide::Theirs), SideChange::Deleted);
    });

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.click(1, &click(Modifiers::default()), cx);
        assert!(dialog.file_to_merge().is_none());
        dialog.accept(ConflictSide::Theirs, window, cx);
    });
    wait_until_idle(&conflicts, 2, cx);
    assert!(!root.join("c.txt").exists());

    conflicts.update_in(cx, |dialog, window, cx| {
        assert_eq!(dialog.notice, None);
        dialog.click(0, &click(Modifiers::default()), cx);
        dialog.accept(ConflictSide::Yours, window, cx);
    });
    wait_until_idle(&conflicts, 1, cx);
    assert_eq!(read(root, "b.txt"), "main\n");

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.accept(ConflictSide::Theirs, window, cx);
    });
    wait_until_idle(&conflicts, 0, cx);
    assert_eq!(read(root, "folder/a.txt"), "topic\n");

    conflicts.update_in(cx, |dialog, window, cx| {
        assert!(dialog.is_resolved());
        dialog.merge(&Confirm, window, cx);
    });
    wait_for(cx, "the end of the dialog", |cx| {
        dialog(&workspace, cx).is_none().then_some(())
    });
    assert_eq!(
        run_git(root, &["log", "-1", "--format=%P"])
            .split(' ')
            .count(),
        2
    );
    assert_eq!(run_git(root, &["status", "--porcelain"]), "");
}

#[gpui::test]
async fn a_rebase_goes_on_to_the_conflicts_of_the_next_commit(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[
        ("a.txt", [Some("base\n"), Some("main\n"), Some("topic\n")]),
        ("b.txt", [Some("base\n"), Some("main\n"), Some("base\n")]),
    ]);
    let root = directory.path();
    run_git(root, &["checkout", "--quiet", "topic"]);
    write(root, "b.txt", "topic\n");
    commit_all(root, "Second change on topic");
    let (workspace, cx) = open_workspace(root, cx).await;
    start(
        &workspace,
        GitOperation::Rebase {
            onto: "main".into(),
        },
        cx,
    );
    let conflicts = wait_for(cx, "the dialog", |cx| dialog(&workspace, cx));
    conflicts.read_with(cx, |dialog, _| {
        assert_eq!(dialog.file_names(), ["a.txt"]);
        assert_eq!(
            dialog.column_title("Yours", |conflicts| &conflicts.yours),
            "Yours (topic)"
        );
        let (yours, theirs) = titles(&dialog.sources[0].conflicts);
        assert_eq!(yours, "Your version, branch topic");
        assert_eq!(theirs, "Changes from main");
    });

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.accept(ConflictSide::Yours, window, cx);
    });
    wait_until_idle(&conflicts, 0, cx);
    assert_eq!(read(root, "a.txt"), "topic\n");
    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.merge(&Confirm, window, cx);
    });
    wait_until_idle(&conflicts, 1, cx);
    conflicts.update_in(cx, |dialog, window, cx| {
        assert_eq!(dialog.file_names(), ["b.txt"]);
        dialog.accept(ConflictSide::Theirs, window, cx);
    });
    wait_until_idle(&conflicts, 0, cx);
    assert_eq!(read(root, "b.txt"), "main\n");
    assert_eq!(run_git(root, &["show", "HEAD:a.txt"]), "topic");
}

#[gpui::test]
async fn a_popped_stash_with_conflicts_opens_the_dialog(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[(
        "file.txt",
        [Some("base\n"), Some("main\n"), Some("topic\n")],
    )]);
    let root = directory.path();
    write(root, "file.txt", "stashed\n");
    run_git(root, &["stash", "--quiet"]);
    write(root, "file.txt", "later\n");
    commit_all(root, "Later");
    let (workspace, cx) = open_workspace(root, cx).await;
    let repository = active_repository(&workspace, cx);
    repository
        .update(cx, |repository, cx| repository.stash_pop(None, cx))
        .detach();
    let conflicts = wait_for(cx, "the dialog", |cx| dialog(&workspace, cx));
    conflicts.read_with(cx, |dialog, _| {
        let (yours, theirs) = titles(&dialog.sources[0].conflicts);
        assert_eq!(yours, "Local Changes");
        assert_eq!(theirs, "Changes from stash");
    });

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.accept(ConflictSide::Theirs, window, cx);
    });
    wait_for(cx, "the end of the dialog", |cx| {
        dialog(&workspace, cx).is_none().then_some(())
    });
    assert_eq!(read(root, "file.txt"), "stashed\n");
    assert_eq!(run_git(root, &["ls-files", "--unmerged"]), "");
    assert_ne!(run_git(root, &["stash", "list"]), "");
}

#[gpui::test]
async fn edits_in_the_conflicted_file_are_not_lost_without_a_question(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[(
        "file.txt",
        [Some("base\n"), Some("main\n"), Some("topic\n")],
    )]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    write(root, "file.txt", "main and topic\n");
    let (workspace, cx) = open_workspace(root, cx).await;
    let conflicts = show_dialog(&workspace, cx);

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.accept(ConflictSide::Yours, window, cx);
    });
    wait_for(cx, "the question", |cx| {
        cx.has_pending_prompt().then_some(())
    });
    cx.simulate_prompt_answer("Cancel");
    wait_until_idle(&conflicts, 1, cx);
    assert_eq!(read(root, "file.txt"), "main and topic\n");

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.accept(ConflictSide::Yours, window, cx);
    });
    wait_for(cx, "the question", |cx| {
        cx.has_pending_prompt().then_some(())
    });
    cx.simulate_prompt_answer("Discard and Accept");
    wait_until_idle(&conflicts, 0, cx);
    assert_eq!(read(root, "file.txt"), "main\n");
}

#[gpui::test]
async fn a_file_too_long_to_compare_is_not_overwritten_without_a_question(cx: &mut TestAppContext) {
    init_test(cx);
    let rest = format!("{}\n", "x".repeat(999)).repeat(9_000);
    let version = |first: &str| format!("{first}\n{rest}");
    let [base, main, topic] = [version("base"), version("main"), version("topic")];
    let directory = diverged(&[("file.txt", [Some(&base), Some(&main), Some(&topic)])]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let edited = version("main and topic");
    write(root, "file.txt", &edited);
    let (workspace, cx) = open_workspace(root, cx).await;
    let conflicts = show_dialog(&workspace, cx);

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.accept(ConflictSide::Yours, window, cx);
    });
    wait_for(cx, "the question", |cx| {
        cx.has_pending_prompt().then_some(())
    });
    cx.simulate_prompt_answer("Cancel");
    wait_until_idle(&conflicts, 1, cx);
    assert!(read(root, "file.txt") == edited, "the edit is still there");
}

#[gpui::test]
async fn two_requests_in_a_row_open_one_merge_window(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[(
        "file.txt",
        [Some("base\n"), Some("main\n"), Some("topic\n")],
    )]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let conflicts = show_dialog(&workspace, cx);

    let (first, second) = conflicts.update(cx, |dialog, cx| {
        let source = &dialog.sources[0];
        let target = || MergeTarget {
            project: dialog.project.clone(),
            repository: source.repository.clone(),
            file: source.conflicts.files[0].clone(),
            yours_title: "Yours".into(),
            theirs_title: "Theirs".into(),
        };
        (
            merge_window::open(target(), |_| {}, cx),
            merge_window::open(target(), |_| {}, cx),
        )
    });
    assert_eq!(first.await.unwrap(), None);
    assert_eq!(second.await.unwrap(), None);
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| merge_window::windows(cx)).len(), 1);
}

#[gpui::test]
async fn a_binary_file_can_only_be_taken_from_one_side(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(&[(
        "image.bin",
        [Some("\0base"), Some("\0main"), Some("\0topic")],
    )]);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let conflicts = show_dialog(&workspace, cx);
    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.merge(&Confirm, window, cx);
    });
    let notice = wait_for(cx, "the reason", |cx| {
        conflicts.read_with(cx, |dialog, _| dialog.notice.clone())
    });
    assert!(notice.0.contains("Accept one side"), "{}", notice.0);

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.accept(ConflictSide::Theirs, window, cx);
    });
    wait_until_idle(&conflicts, 0, cx);
    assert_eq!(read(root, "image.bin"), "\0topic");
}

#[gpui::test]
async fn several_files_are_selected_and_grouped(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(FILES);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let conflicts = show_dialog(&workspace, cx);

    conflicts.update_in(cx, |dialog, window, cx| {
        dialog.click(0, &click(Modifiers::default()), cx);
        dialog.click(2, &click(Modifiers::shift()), cx);
        assert_eq!(dialog.selected.len(), 3);
        dialog.click(1, &click(Modifiers::secondary_key(cx)), cx);
        assert_eq!(dialog.selected.len(), 2);

        dialog.is_grouped_by_directory = true;
        dialog.rebuild_rows(cx);
        assert_eq!(dialog.rows.len(), 5);
        assert_eq!(dialog.rows[3], Row::Folder("folder".into()));
        assert_eq!(dialog.selected.len(), 2);

        dialog.select_all(&SelectAllFiles, window, cx);
        dialog.accept(ConflictSide::Yours, window, cx);
    });
    wait_until_idle(&conflicts, 0, cx);
    assert_eq!(read(root, "folder/a.txt"), "main\n");
    assert_eq!(read(root, "b.txt"), "main\n");
    assert_eq!(read(root, "c.txt"), "main\n");
}

/// The first two can be resolved without a decision.
const SIMPLE_FILES: &[(&str, [Option<&str>; 3])] = &[
    (
        "a.txt",
        [
            Some("one two three\nend\n"),
            Some("ONE two three\nend\n"),
            Some("one two THREE\nend\n"),
        ],
    ),
    (
        "b.txt",
        [
            Some("size = 1 + height\n"),
            Some("width = 1 + height\n"),
            Some("size = 1 + depth\n"),
        ],
    ),
    (
        "c.txt",
        [
            Some("one two three\nkept\nlast\n"),
            Some("ONE two three\nkept\nmain\n"),
            Some("one two THREE\nkept\ntopic\n"),
        ],
    ),
];

fn unmerged(root: &std::path::Path) -> String {
    run_git(root, &["ls-files", "--unmerged"])
}

#[track_caller]
fn propose_simple(
    dialog: &Entity<ConflictsDialog>,
    cx: &mut VisualTestContext,
) -> (Vec<String>, Vec<String>) {
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.find_simple_conflicts(&ResolveAllSimpleConflicts, window, cx);
    });
    wait_for(cx, "the files that can be resolved", |cx| {
        dialog.read_with(cx, |dialog, _| {
            let proposal = dialog.proposal.as_ref()?;
            let name = |file: &ConflictedFile| file.path.as_unix_str().to_string();
            Some((
                proposal
                    .solved
                    .iter()
                    .map(|solved| name(&solved.file))
                    .collect(),
                proposal
                    .others
                    .iter()
                    .map(|(_, file, _)| name(file))
                    .collect(),
            ))
        })
    })
}

#[gpui::test]
async fn simple_conflicts_are_shown_resolved_and_brought_back(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(SIMPLE_FILES);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let before = unmerged(root);
    let markers = read(root, "a.txt");
    let undecided = read(root, "c.txt");
    let (workspace, cx) = open_workspace(root, cx).await;
    let conflicts = show_dialog(&workspace, cx);

    let (solved, others) = propose_simple(&conflicts, cx);
    assert_eq!(solved, ["a.txt", "b.txt"]);
    assert_eq!(others, ["c.txt"]);
    // Escape goes back to the list, and nothing has happened.
    conflicts.update_in(cx, |dialog, window, cx| dialog.cancel(&Cancel, window, cx));
    cx.run_until_parked();
    assert!(dialog(&workspace, cx).is_some());
    assert_eq!(unmerged(root), before);
    assert_eq!(read(root, "a.txt"), markers);

    propose_simple(&conflicts, cx);
    conflicts.update_in(cx, |dialog, window, cx| dialog.resolve_proposed(window, cx));
    wait_until_idle(&conflicts, 1, cx);
    assert_eq!(read(root, "a.txt"), "ONE two THREE\nend\n");
    assert_eq!(read(root, "b.txt"), "width = 1 + depth\n");
    assert_eq!(read(root, "c.txt"), undecided);
    assert_eq!(
        run_git(root, &["diff", "--name-only", "--diff-filter=U"]),
        "c.txt"
    );

    cx.dispatch_action(zed_actions::toast::RunAction);
    wait_for(cx, "the conflicts", |_| {
        (unmerged(root) == before && read(root, "a.txt") == markers).then_some(())
    });
    assert_eq!(read(root, "c.txt"), undecided);
}

#[gpui::test]
async fn a_conflict_does_not_come_back_over_later_work(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = diverged(SIMPLE_FILES);
    let root = directory.path();
    run_into_conflict(root, &["merge", "topic"]);
    let (workspace, cx) = open_workspace(root, cx).await;
    let conflicts = show_dialog(&workspace, cx);
    propose_simple(&conflicts, cx);

    // Somebody edits a file while the list is on the screen.
    write(root, "b.txt", "my own text\n");
    conflicts.update_in(cx, |dialog, window, cx| dialog.resolve_proposed(window, cx));
    wait_until_idle(&conflicts, 2, cx);
    assert_eq!(read(root, "b.txt"), "my own text\n");
    assert_eq!(read(root, "a.txt"), "ONE two THREE\nend\n");

    write(root, "a.txt", "ONE two THREE\nand more\n");
    let staged = run_git(root, &["ls-files", "--stage", "a.txt"]);
    cx.dispatch_action(zed_actions::toast::RunAction);
    for _ in 0..50 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(read(root, "a.txt"), "ONE two THREE\nand more\n");
    assert_eq!(run_git(root, &["ls-files", "--stage", "a.txt"]), staged);
}
