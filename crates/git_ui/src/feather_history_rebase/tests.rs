use super::*;
use crate::feather_history::tests::{
    COMMITS, assert_in_window, git, let_git_end, open, read, repository_with,
    small_window_at_a_large_zoom, subjects, wait_for, write,
};
use gpui::TestAppContext;
use pretty_assertions::assert_eq;

/// The oldest commit first.
fn plan_of(subjects: &[&str]) -> RebasePlan {
    let commits = subjects
        .iter()
        .rev()
        .map(|subject| HistoryCommit {
            sha: format!("sha of {subject}"),
            parent: Some("parent".into()),
            author_name: "Author".into(),
            author_email: "author@example.com".into(),
            timestamp: 0,
            message: subject.to_string(),
        })
        .collect();
    let history = EditableHistory {
        head: Some("head".into()),
        commits,
        is_trusted: true,
        ..EditableHistory::default()
    };
    RebasePlan::new(&history, &format!("sha of {}", subjects[0]))
}

fn listed(plan: &RebasePlan) -> Vec<(&str, StepKind)> {
    plan.commits
        .iter()
        .map(|planned| (planned.commit.subject(), planned.kind))
        .collect()
}

fn rows(rows: &[usize]) -> BTreeSet<usize> {
    rows.iter().copied().collect()
}

#[test]
fn test_marked_commits_go_to_their_targets() {
    let plan = plan_of(&["one", "two", "fixup! one", "squash! one", "fixup! gone"]);
    assert_eq!(
        listed(&plan),
        [
            ("one", StepKind::Pick),
            ("fixup! one", StepKind::Fixup),
            ("squash! one", StepKind::Squash),
            ("two", StepKind::Pick),
            ("fixup! gone", StepKind::Pick),
        ]
    );
    assert!(!plan.is_modified());
}

#[test]
fn test_squash_joins_messages_and_fixup_does_not() {
    let mut plan = plan_of(&["one", "two", "three"]);
    assert_eq!(plan.join(&rows(&[0]), StepKind::Squash), None);
    assert_eq!(plan.join(&rows(&[1]), StepKind::Squash), Some(rows(&[1])));
    assert_eq!(plan.message(0), "one\n\ntwo");
    plan.set_message(0, "both");
    plan.join(&rows(&[2]), StepKind::Fixup);
    assert_eq!(plan.message(0), "both");
    assert_eq!(
        plan.result(),
        [ResultingCommit {
            subject: "both".into(),
            count: 3,
            stops: false
        }]
    );
    let steps = plan.steps();
    assert_eq!(steps[0].message.as_deref(), Some("both"));
    assert_eq!(steps[1].message, None);
}

#[test]
fn test_several_commits_are_joined_with_the_first_of_them() {
    let mut plan = plan_of(&["one", "two", "three", "four"]);
    assert_eq!(plan.join(&rows(&[1, 3]), StepKind::Fixup), Some(rows(&[2])));
    assert_eq!(
        listed(&plan),
        [
            ("one", StepKind::Pick),
            ("two", StepKind::Pick),
            ("four", StepKind::Fixup),
            ("three", StepKind::Pick),
        ]
    );
}

#[test]
fn test_moves_stop_at_the_ends_and_a_squash_cannot_be_first() {
    let mut plan = plan_of(&["one", "two", "three"]);
    assert_eq!(plan.shift(&rows(&[0, 1]), false), rows(&[0, 1]));
    assert_eq!(plan.shift(&rows(&[0, 1]), true), rows(&[1, 2]));
    assert_eq!(
        listed(&plan).iter().map(|row| row.0).collect::<Vec<_>>(),
        ["three", "one", "two"]
    );
    plan.join(&rows(&[1]), StepKind::Fixup);
    assert_eq!(plan.problem(), None);
    plan.move_to(1, 0);
    assert!(plan.problem().is_some());
    plan.set_kind(&rows(&[0]), StepKind::Drop);
    assert_eq!(plan.problem(), None);
    assert_eq!(plan.result().len(), 2);
}

#[gpui::test]
async fn test_the_dialog_reorders_rewords_and_drops(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    write(root, "base.txt", "unsaved\n");
    let (project, cx) = open(root, cx).await;
    let oldest = git(root, &["rev-parse", "HEAD~2"]).parse().unwrap();
    project.act(cx, |actions, repository, window, cx| {
        actions.rebase_from(oldest, repository, window, cx);
    });
    let dialog = project.wait_for_modal::<RebaseDialog>(cx);
    cx.run_until_parked();
    // "one" is dropped, "three" goes before "two" and gets another message.
    cx.simulate_keystrokes("alt-d down alt-down");
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.kinds()),
        [
            ("one".to_string(), StepKind::Drop),
            ("three".to_string(), StepKind::Pick),
            ("two".to_string(), StepKind::Pick),
        ]
    );
    cx.simulate_keystrokes("up f2");
    let editor = dialog.read_with(cx, |dialog, _| dialog.editor().clone());
    editor.update_in(cx, |editor, window, cx| {
        assert_eq!(editor.text(cx), "three");
        editor.set_text("tres", window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape enter");
    wait_for(cx, "the rebase", |_| {
        subjects(root) == ["two", "tres", "base"]
    });
    project.wait_until_idle(cx);
    assert!(!root.join("one.txt").exists());
    assert_eq!(read(root, "base.txt"), "unsaved\n");
}

#[gpui::test]
async fn test_a_changed_plan_is_only_discarded_after_a_question(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    let head = git(root, &["rev-parse", "HEAD"]);
    let (project, cx) = open(root, cx).await;
    let oldest = git(root, &["rev-parse", "HEAD~2"]).parse().unwrap();
    project.act(cx, |actions, repository, window, cx| {
        actions.rebase_from(oldest, repository, window, cx);
    });
    project.wait_for_modal::<RebaseDialog>(cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-d");
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    let (title, _) = cx.pending_prompt().expect("there is no question");
    assert_eq!(title, "Discard changes and cancel rebase?");
    cx.simulate_prompt_answer("Continue Rebasing");
    cx.run_until_parked();
    assert!(project.modal::<RebaseDialog>(cx).is_some());

    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();
    assert!(project.modal::<RebaseDialog>(cx).is_none());
    assert_eq!(git(root, &["rev-parse", "HEAD"]), head);
}

#[gpui::test]
async fn test_the_rebase_dialog_fits_a_small_window(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    let (project, cx) = open(root, cx).await;
    let oldest = git(root, &["rev-parse", "HEAD~2"]).parse().unwrap();
    project.act(cx, |actions, repository, window, cx| {
        actions.rebase_from(oldest, repository, window, cx);
    });
    project.wait_for_modal::<RebaseDialog>(cx);
    small_window_at_a_large_zoom(cx);
    assert_in_window("rebase-title", cx);
    assert_in_window("rebase-buttons", cx);
    let_git_end(cx);
}
