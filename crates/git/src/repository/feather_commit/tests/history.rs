use super::*;
use pretty_assertions::assert_eq;

impl TestRepository {
    /// `main` with a commit for each file, and the first `pushed` of them on a remote branch.
    fn with_commits(files: &[(&str, &str, &str)], pushed: usize, cx: &mut TestAppContext) -> Self {
        let this = Self::new(cx);
        for (index, (path, content, message)) in files.iter().enumerate() {
            this.write(path, content);
            this.commit_all(message);
            if index + 1 == pushed {
                this.run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            }
        }
        this
    }

    async fn history(&self) -> EditableHistory {
        self.git.editable_history(&self.environment).await.unwrap()
    }

    #[track_caller]
    fn sha(&self, revision: &str) -> String {
        self.run(&["rev-parse", revision]).trim().to_string()
    }

    /// The first lines of the commits, the newest first.
    #[track_caller]
    fn subjects(&self) -> Vec<String> {
        self.run(&["log", "--format=%s"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[track_caller]
    fn status(&self) -> String {
        self.run(&["status", "--porcelain"]).trim_end().to_string()
    }

    async fn edit(&self, edit: Result<HistoryEdit>) -> Result<HistoryOutcome> {
        self.git.edit_history(edit?, &self.environment).await
    }

    async fn changed(&self, edit: Result<HistoryEdit>) -> HistoryChange {
        match self.edit(edit).await.unwrap() {
            HistoryOutcome::Changed(change) => change,
            outcome => panic!("expected a change instead of {outcome:?}"),
        }
    }

    async fn take_back(&self, change: &HistoryChange) -> Result<Option<String>> {
        self.git
            .undo_history_change(change, &self.environment)
            .await
    }
}

const THREE_FILES: [(&str, &str, &str); 4] = [
    ("base.txt", "base\n", "base"),
    ("one.txt", "one\n", "one"),
    ("two.txt", "two\n", "two"),
    ("three.txt", "three\n", "three"),
];

/// Commits after `base` that all change the same line.
const SAME_LINE: [(&str, &str, &str); 4] = [
    ("a.txt", "base\n", "base"),
    ("a.txt", "one\n", "one"),
    ("a.txt", "two\n", "two"),
    ("a.txt", "three\n", "three"),
];

#[gpui::test]
async fn test_only_unpushed_commits_of_the_branch_can_be_edited(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 2, cx);
    let history = repository.history().await;
    assert_eq!(history.branch.as_deref(), Some("main"));
    let subjects: Vec<_> = history.commits.iter().map(HistoryCommit::subject).collect();
    assert_eq!(subjects, ["three", "two"]);
    let pushed = repository.sha("HEAD~2");
    assert!(
        history
            .refusal(&pushed)
            .unwrap()
            .contains("no remote branch has")
    );
    assert_eq!(history.refusal(&repository.sha("HEAD~1")), None);

    // Even when the caller did not look at the reason, nothing happens.
    let before = repository.state();
    let edit = HistoryEdit {
        head: repository.sha("HEAD"),
        steps: ["HEAD~2", "HEAD~1", "HEAD"]
            .into_iter()
            .map(|revision| HistoryStep {
                sha: repository.sha(revision),
                kind: StepKind::Pick,
                message: Some("changed".into()),
            })
            .collect(),
        reason: "test".into(),
    };
    let error = repository.edit(Ok(edit)).await.unwrap_err();
    assert!(error.to_string().contains("no remote branch has"));
    assert_eq!(repository.state(), before);
}

#[gpui::test]
async fn test_a_merge_ends_the_commits_that_can_be_edited(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES[..2], 1, cx);
    repository.run(&["checkout", "--quiet", "-b", "side", "HEAD~1"]);
    repository.write("side.txt", "side\n");
    repository.commit_all("side");
    repository.run(&["checkout", "--quiet", "main"]);
    repository.run(&["merge", "--quiet", "--no-edit", "side"]);
    repository.write("after.txt", "after\n");
    repository.commit_all("after");

    let history = repository.history().await;
    assert_eq!(history.commits.len(), 1);
    assert_eq!(
        history.refusal(&repository.sha("HEAD~1")).as_deref(),
        Some("A merge cannot be edited.")
    );
    assert_eq!(
        history.refusal(&repository.sha("HEAD~2")).as_deref(),
        Some("There is a merge after this commit, so it cannot be edited.")
    );
    assert!(
        history
            .drop_commits(&[repository.sha("HEAD"), repository.sha("HEAD~1")])
            .is_err()
    );
}

#[gpui::test]
async fn test_reword_an_older_commit_and_take_it_back(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    let old_head = repository.sha("HEAD");
    // An uncommitted and a staged change, and a file that Git does not know.
    repository.write("one.txt", "one\nunsaved\n");
    repository.write("staged.txt", "staged\n");
    repository.run(&["add", "staged.txt"]);
    repository.write("unknown.txt", "unknown\n");
    let status = repository.status();
    let author = "--format=%an %ae %at";
    let authors = repository.run(&["log", author]);

    let history = repository.history().await;
    let change = repository
        .changed(history.reword(&repository.sha("HEAD~2"), "uno\n\n# stays\n".into()))
        .await;
    assert_eq!(repository.subjects(), ["three", "two", "uno", "base"]);
    assert_eq!(
        repository
            .run(&["log", "--format=%B", "--max-count=1", "HEAD~2"])
            .trim_end(),
        "uno\n\n# stays"
    );
    assert_eq!(repository.run(&["log", author]), authors);
    assert_eq!(repository.status(), status);
    assert_eq!(repository.read("one.txt"), b"one\nunsaved\n");
    assert!(!change.moves_files);
    let log = repository.run(&["reflog", "--format=%gs", "--max-count=1", "main"]);
    assert!(log.contains("reword ") && log.contains(" one"), "{log}");

    assert_eq!(repository.take_back(&change).await.unwrap(), None);
    assert_eq!(repository.sha("HEAD"), old_head);
    assert_eq!(repository.status(), status);
}

#[gpui::test]
async fn test_the_first_commit_can_be_reworded(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 0, cx);
    let history = repository.history().await;
    repository
        .changed(history.reword(&repository.sha("HEAD~3"), "start".into()))
        .await;
    assert_eq!(repository.subjects(), ["three", "two", "one", "start"]);
    assert_eq!(repository.status(), "");
}

#[gpui::test]
async fn test_the_first_commit_can_be_dropped(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 0, cx);
    let history = repository.history().await;
    let change = repository
        .changed(history.drop_commits(&[repository.sha("HEAD~3")]))
        .await;
    assert_eq!(repository.subjects(), ["three", "two", "one"]);
    assert_eq!(repository.run(&["ls-files"]), "one.txt\nthree.txt\ntwo.txt");
    assert_eq!(repository.status(), "");
    repository.take_back(&change).await.unwrap();
    assert_eq!(repository.read("base.txt"), b"base\n");
    assert_eq!(repository.status(), "");
}

#[gpui::test]
async fn test_commits_in_another_encoding_stay_readable(cx: &mut TestAppContext) {
    for encoding in ["encoding ISO-8859-1\n", ""] {
        let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
        repository.run(&["config", "i18n.commitEncoding", "ISO-8859-1"]);
        let mut raw = format!(
            "tree {}\nparent {}\n",
            repository.sha("HEAD^{tree}"),
            repository.sha("HEAD~1")
        )
        .into_bytes();
        raw.extend_from_slice(
            b"author Ren\xe9 <rene@example.com> 1700000000 +0100\ncommitter Test <test@example.com> 1700000000 +0100\n",
        );
        raw.extend_from_slice(encoding.as_bytes());
        raw.extend_from_slice(b"\ncaf\xe9\n");
        let git = repository.git.git(&repository.environment, None);
        let old = run(
            &git,
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            Some(&raw),
        )
        .await
        .unwrap();
        let old = String::from_utf8(old).unwrap();
        repository.run(&["update-ref", "refs/heads/main", old.trim()]);

        let history = repository.history().await;
        assert_eq!(history.commits[0].author_name, "René");
        assert_eq!(history.commits[0].message, "café");
        repository
            .changed(history.reword(&repository.sha("HEAD~1"), "zwölf".into()))
            .await;
        assert_eq!(
            repository.run(&[
                "log",
                "--max-count=2",
                "--encoding=UTF-8",
                "--format=%an, %s, %e"
            ]),
            "René, café, \nTest, zwölf,"
        );
    }
}

#[gpui::test]
async fn test_dropping_a_commit_changes_only_its_files(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    repository.write("base.txt", "base\nunsaved\n");
    repository.write("staged.txt", "staged\n");
    repository.run(&["add", "staged.txt"]);
    let status = repository.status();

    let history = repository.history().await;
    let change = repository
        .changed(history.drop_commits(&[repository.sha("HEAD~1")]))
        .await;
    assert_eq!(repository.subjects(), ["three", "one", "base"]);
    assert!(!repository.directory.path().join("two.txt").exists());
    assert_eq!(repository.read("three.txt"), b"three\n");
    assert_eq!(repository.status(), status);
    assert_eq!(change.warning, None);

    repository.take_back(&change).await.unwrap();
    assert_eq!(repository.read("two.txt"), b"two\n");
    assert_eq!(repository.status(), status);
}

#[gpui::test]
async fn test_uncommitted_changes_in_the_way_are_stashed_and_come_back(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(
        &[
            ("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n", "base"),
            ("a.txt", "one\n2\n3\n4\n5\n6\n7\n8\n9\n", "first line"),
            ("b.txt", "b\n", "b"),
        ],
        1,
        cx,
    );
    repository.write("a.txt", "one\n2\n3\n4\n5\n6\n7\n8\nunsaved\n");
    let history = repository.history().await;
    let change = repository
        .changed(history.drop_commits(&[repository.sha("HEAD~1")]))
        .await;
    assert_eq!(change.warning, None);
    assert_eq!(
        repository.read("a.txt"),
        b"1\n2\n3\n4\n5\n6\n7\n8\nunsaved\n"
    );
    assert_eq!(repository.run(&["stash", "list"]).trim(), "");

    // The same way back.
    assert_eq!(repository.take_back(&change).await.unwrap(), None);
    assert_eq!(
        repository.read("a.txt"),
        b"one\n2\n3\n4\n5\n6\n7\n8\nunsaved\n"
    );
}

#[gpui::test]
async fn test_uncommitted_changes_that_do_not_fit_stay_in_the_stash(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(
        &[
            ("a.txt", "base\n", "base"),
            ("a.txt", "one\n", "one"),
            ("b.txt", "b\n", "b"),
        ],
        1,
        cx,
    );
    repository.write("a.txt", "one and unsaved\n");
    let history = repository.history().await;
    let change = repository
        .changed(history.drop_commits(&[repository.sha("HEAD~1")]))
        .await;
    let warning = change.warning.unwrap();
    assert!(warning.contains("a.txt"), "{warning}");
    assert_eq!(repository.subjects(), ["b", "base"]);
    let stashed = repository.run(&["show", "stash@{0}:a.txt"]);
    assert_eq!(stashed.trim_end(), "one and unsaved");
}

#[gpui::test]
async fn test_a_file_that_git_does_not_know_is_never_overwritten(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    repository.run(&["rm", "--quiet", "base.txt"]);
    repository.run(&["commit", "--quiet", "-m", "remove base"]);
    repository.write("base.txt", "mine\n");
    let before = repository.state();
    let history = repository.history().await;
    let error = repository
        .edit(history.drop_commits(&[repository.sha("HEAD")]))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("base.txt"), "{error:#}");
    assert_eq!(repository.read("base.txt"), b"mine\n");
    assert_eq!(repository.state().0, before.0);
    assert_eq!(repository.run(&["stash", "list"]).trim(), "");
}

#[gpui::test]
async fn test_an_ignored_file_is_never_overwritten(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(
        &[
            ("base.txt", "base\n", "base"),
            ("local.txt", "shared\n", "add local"),
        ],
        1,
        cx,
    );
    repository.run(&["rm", "--quiet", "local.txt"]);
    repository.write(".gitignore", "local.txt\n");
    repository.commit_all("ignore local");
    repository.write("later.txt", "later\n");
    repository.commit_all("later");
    repository.write("local.txt", "mine\n");
    let before = repository.state();

    let history = repository.history().await;
    let error = repository
        .edit(history.drop_commits(&[repository.sha("HEAD~1")]))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("local.txt"), "{error:#}");
    assert_eq!(repository.read("local.txt"), b"mine\n");

    // Git's own rebase goes through the commit that has the file.
    let mut steps = history.steps_from(&repository.sha("HEAD~2")).unwrap();
    steps[0].kind = StepKind::Edit;
    let error = repository.edit(history.rebase(steps)).await.unwrap_err();
    assert!(format!("{error:#}").contains("local.txt"), "{error:#}");
    assert_eq!(repository.read("local.txt"), b"mine\n");
    assert_eq!(repository.state(), before);
}

#[gpui::test]
async fn test_a_staged_version_that_does_not_fit_stays_in_the_stash(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(
        &[
            ("a.txt", "base\n", "base"),
            ("a.txt", "one\n", "one"),
            ("b.txt", "b\n", "b"),
        ],
        1,
        cx,
    );
    repository.write("a.txt", "only staged\n");
    repository.run(&["add", "a.txt"]);
    repository.write("a.txt", "one\n");
    let history = repository.history().await;
    let change = repository
        .changed(history.drop_commits(&[repository.sha("HEAD~1")]))
        .await;
    let warning = change.warning.unwrap();
    assert!(warning.contains("a.txt"), "{warning}");
    assert_eq!(repository.subjects(), ["b", "base"]);
    assert_eq!(
        repository.run(&["show", "stash@{0}^2:a.txt"]),
        "only staged"
    );
}

#[gpui::test]
async fn test_squash_joins_commits_that_are_apart(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    let history = repository.history().await;
    let change = repository
        .changed(history.squash(
            &[repository.sha("HEAD"), repository.sha("HEAD~2")],
            "one and three".into(),
        ))
        .await;
    assert_eq!(repository.subjects(), ["two", "one and three", "base"]);
    assert_eq!(
        repository
            .run(&["show", "--format=", "--name-only", "HEAD~1"])
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["one.txt", "three.txt"]
    );
    assert!(!change.moves_files);
    assert_eq!(repository.status(), "");
}

#[gpui::test]
async fn test_a_rebase_reorders_squashes_and_drops_at_once(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(
        &[
            ("base.txt", "base\n", "base"),
            ("one.txt", "one\n", "one"),
            ("two.txt", "two\n", "two\n\nbody of two"),
            ("three.txt", "three\n", "three"),
            ("four.txt", "four\n", "four"),
        ],
        1,
        cx,
    );
    let step = |revision: &str, kind| HistoryStep {
        sha: repository.sha(revision),
        kind,
        message: None,
    };
    let steps = vec![
        step("HEAD~1", StepKind::Pick),
        step("HEAD~2", StepKind::Squash),
        step("HEAD", StepKind::Pick),
        step("HEAD~3", StepKind::Drop),
    ];
    let history = repository.history().await;
    repository.changed(history.rebase(steps)).await;
    assert_eq!(repository.subjects(), ["four", "three", "base"]);
    assert_eq!(
        repository
            .run(&["log", "--format=%B", "--max-count=1", "HEAD~1"])
            .trim_end(),
        "three\n\ntwo\n\nbody of two"
    );
    assert!(!repository.directory.path().join("one.txt").exists());
    assert_eq!(repository.status(), "");
}

#[gpui::test]
async fn test_the_first_step_cannot_be_a_squash(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    let before = repository.state();
    let history = repository.history().await;
    let mut steps = history.steps_from(&repository.sha("HEAD~1")).unwrap();
    steps[0].kind = StepKind::Fixup;
    assert!(problem_of_steps(&steps).is_some());
    assert!(repository.edit(history.rebase(steps)).await.is_err());

    // A list without one of the commits would lose it.
    let mut steps = history.steps_from(&repository.sha("HEAD~2")).unwrap();
    steps.remove(1);
    assert!(repository.edit(history.rebase(steps)).await.is_err());
    assert_eq!(repository.state(), before);
}

#[gpui::test]
async fn test_a_conflict_waits_and_can_be_aborted(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&SAME_LINE, 1, cx);
    let old_head = repository.sha("HEAD");
    repository.write("unknown.txt", "unknown\n");
    let history = repository.history().await;
    let outcome = repository
        .edit(history.drop_commits(&[repository.sha("HEAD~1")]))
        .await
        .unwrap();
    let HistoryOutcome::Stopped { previous, message } = outcome else {
        panic!("expected a stop instead of {outcome:?}");
    };
    assert_eq!(previous, old_head);
    assert!(message.contains("CONFLICT"), "{message}");
    assert_eq!(
        repository.git.unfinished_operation(),
        Some(UnfinishedOperation::Rebase)
    );
    // Nothing else starts meanwhile.
    let history = repository.history().await;
    assert_eq!(
        history.refusal(&old_head).as_deref(),
        Some("Finish the rebase first.")
    );
    repository.run(&["rebase", "--abort"]);
    assert_eq!(repository.sha("HEAD"), old_head);
    assert_eq!(repository.read("a.txt"), b"three\n");
}

#[gpui::test]
async fn test_a_conflict_that_is_solved_ends_with_the_chosen_messages(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&SAME_LINE, 1, cx);
    let old_head = repository.sha("HEAD");
    let history = repository.history().await;
    let mut steps = history.steps_from(&repository.sha("HEAD~2")).unwrap();
    steps[1].kind = StepKind::Drop;
    steps[2].message = Some("it's \"new\" $HOME".into());
    let outcome = repository.edit(history.rebase(steps)).await.unwrap();
    assert!(matches!(outcome, HistoryOutcome::Stopped { .. }));

    repository.write("a.txt", "solved\n");
    repository.run(&["add", "a.txt"]);
    repository.run(&["-c", "core.editor=:", "rebase", "--continue"]);
    assert_eq!(repository.subjects(), ["it's \"new\" $HOME", "one", "base"]);

    let change = repository
        .git
        .finished_rebase(&old_head, &repository.environment)
        .await
        .unwrap()
        .unwrap();
    repository.take_back(&change).await.unwrap();
    assert_eq!(repository.sha("HEAD"), old_head);
    assert_eq!(repository.read("a.txt"), b"three\n");
    assert_eq!(repository.status(), "");
}

#[gpui::test]
async fn test_only_what_the_rebase_did_can_be_taken_back(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&SAME_LINE, 1, cx);
    let old_head = repository.sha("HEAD");
    let finished = || {
        repository
            .git
            .finished_rebase(&old_head, &repository.environment)
    };
    let history = repository.history().await;
    repository
        .edit(history.drop_commits(&[repository.sha("HEAD~1")]))
        .await
        .unwrap();
    assert_eq!(finished().await.unwrap(), None);
    repository.write("a.txt", "solved\n");
    repository.run(&["add", "a.txt"]);
    repository.run(&["-c", "core.editor=:", "rebase", "--continue"]);
    assert!(finished().await.unwrap().is_some());

    // Another branch must not be moved to where this one was.
    repository.run(&["checkout", "--quiet", "-b", "other"]);
    assert_eq!(finished().await.unwrap(), None);
    // A commit after the rebase would be lost.
    repository.run(&["checkout", "--quiet", "main"]);
    repository.write("late.txt", "late\n");
    repository.commit_all("late");
    assert_eq!(finished().await.unwrap(), None);
}

#[gpui::test]
async fn test_a_rebase_that_a_hook_refuses_changes_nothing(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    repository.write_hook("pre-rebase", "echo not today >&2\nexit 1");
    repository.write("base.txt", "unsaved\n");
    repository.write("staged.txt", "staged\n");
    repository.run(&["add", "staged.txt"]);
    let status = repository.status();
    let old_head = repository.sha("HEAD");

    let history = repository.history().await;
    let mut steps = history.steps_from(&repository.sha("HEAD~2")).unwrap();
    steps[1].kind = StepKind::Edit;
    let error = repository.edit(history.rebase(steps)).await.unwrap_err();
    assert!(format!("{error:#}").contains("not today"), "{error:#}");
    assert_eq!(repository.git.unfinished_operation(), None);
    assert_eq!(repository.sha("HEAD"), old_head);
    assert_eq!(repository.read("base.txt"), b"unsaved\n");
    assert_eq!(repository.status(), status);
    assert_eq!(repository.run(&["stash", "list"]), "");
}

#[gpui::test]
async fn test_a_rebase_does_not_forget_what_is_staged(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    repository.write("base.txt", "staged\n");
    repository.run(&["add", "base.txt"]);
    repository.write("base.txt", "staged and more\n");
    let before = repository.state();
    let history = repository.history().await;
    let mut steps = history.steps_from(&repository.sha("HEAD~2")).unwrap();
    steps[1].kind = StepKind::Edit;
    let error = repository.edit(history.rebase(steps)).await.unwrap_err();
    assert!(format!("{error:#}").contains("base.txt"), "{error:#}");
    assert_eq!(repository.state(), before);
    assert_eq!(repository.run(&["show", ":base.txt"]), "staged");
}

#[gpui::test]
async fn test_a_rebase_that_a_hook_stops_can_be_aborted(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    let old_head = repository.sha("HEAD");
    repository.write_hook("prepare-commit-msg", "exit 1");
    repository.write("base.txt", "unsaved\n");
    repository.write("staged.txt", "staged\n");
    repository.run(&["add", "staged.txt"]);
    let status = repository.status();
    let history = repository.history().await;
    let mut steps = history.steps_from(&repository.sha("HEAD~2")).unwrap();
    steps[0].kind = StepKind::Drop;
    steps[2].kind = StepKind::Edit;
    let outcome = repository.edit(history.rebase(steps)).await.unwrap();
    assert!(matches!(outcome, HistoryOutcome::Stopped { .. }));
    repository.run(&["rebase", "--abort"]);
    assert_eq!(repository.sha("HEAD"), old_head);
    assert_eq!(repository.status(), status);
    assert_eq!(repository.read("base.txt"), b"unsaved\n");
}

#[gpui::test]
async fn test_a_skipped_commit_gives_its_message_to_no_other(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&SAME_LINE, 1, cx);
    let history = repository.history().await;
    let mut steps = history.steps_from(&repository.sha("HEAD~2")).unwrap();
    steps[1].kind = StepKind::Drop;
    steps[2].message = Some("new".into());
    repository.edit(history.rebase(steps)).await.unwrap();
    repository.run(&["-c", "core.editor=:", "rebase", "--skip"]);
    assert_eq!(repository.subjects(), ["one", "base"]);
}

#[gpui::test]
async fn test_a_stop_to_edit_keeps_uncommitted_changes(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    repository.write("base.txt", "unsaved\n");
    let history = repository.history().await;
    let mut steps = history.steps_from(&repository.sha("HEAD~2")).unwrap();
    steps[1].kind = StepKind::Edit;
    let outcome = repository.edit(history.rebase(steps)).await.unwrap();
    let HistoryOutcome::Stopped { message, .. } = outcome else {
        panic!("expected a stop instead of {outcome:?}");
    };
    assert!(message.contains("edit this commit"), "{message}");
    assert_eq!(repository.subjects(), ["two", "one", "base"]);
    repository.run(&["rebase", "--continue"]);
    assert_eq!(repository.subjects(), ["three", "two", "one", "base"]);
    assert_eq!(repository.read("base.txt"), b"unsaved\n");
}

#[gpui::test]
async fn test_a_commit_that_brings_nothing_is_left_out(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(
        &[
            ("a.txt", "base\n", "base"),
            ("b.txt", "b\n", "add b"),
            ("c.txt", "c\n", "add c"),
        ],
        1,
        cx,
    );
    repository.run(&["rm", "--quiet", "b.txt"]);
    repository.run(&["commit", "--quiet", "-m", "remove b"]);
    let history = repository.history().await;
    let change = repository
        .changed(history.drop_commits(&[repository.sha("HEAD~2")]))
        .await;
    assert_eq!(change.left_out, ["remove b"]);
    assert_eq!(repository.subjects(), ["add c", "base"]);
}

#[gpui::test]
async fn test_undoing_the_last_commit_keeps_its_changes(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    let old_head = repository.sha("HEAD");
    let error = repository
        .git
        .undo_last_commit(&repository.sha("HEAD~1"), &repository.environment)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("last commit"));

    let (change, paths) = repository
        .git
        .undo_last_commit(&old_head, &repository.environment)
        .await
        .unwrap();
    assert_eq!(paths, [repo_path("three.txt")]);
    assert_eq!(repository.subjects(), ["two", "one", "base"]);
    assert_eq!(repository.status(), "A  three.txt");
    assert_eq!(repository.read("three.txt"), b"three\n");

    repository.take_back(&change).await.unwrap();
    assert_eq!(repository.sha("HEAD"), old_head);
    assert_eq!(repository.status(), "");
}

#[gpui::test]
async fn test_extracted_files_get_a_commit_of_their_own(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES[..1], 1, cx);
    repository.write("one.txt", "one\n");
    repository.write("two.txt", "two\n");
    repository.commit_all("both");
    repository.write("three.txt", "three\n");
    repository.commit_all("three");
    let head = repository.sha("HEAD");
    let commit = repository.sha("HEAD~1");
    let extract = |paths: Vec<RepoPath>| {
        let (repository, commit, head) = (&repository, &commit, &head);
        async move {
            repository
                .git
                .extract_from_commit(commit, &paths, "only two", head, &repository.environment)
                .await
        }
    };
    let error = extract(vec![repo_path("one.txt"), repo_path("two.txt")])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("at least one file"));

    let change = extract(vec![repo_path("two.txt")]).await.unwrap();
    assert_eq!(repository.subjects(), ["three", "only two", "both", "base"]);
    let files = |revision| {
        repository
            .run(&["show", "--format=", "--name-only", revision])
            .trim()
            .to_string()
    };
    assert_eq!(files("HEAD~1"), "two.txt");
    assert_eq!(files("HEAD~2"), "one.txt");
    assert_eq!(repository.status(), "");
    repository.take_back(&change).await.unwrap();
    assert_eq!(repository.sha("HEAD"), head);
}

#[gpui::test]
async fn test_nothing_is_edited_or_taken_back_once_the_branch_moved(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    let history = repository.history().await;
    let edit = history.reword(&repository.sha("HEAD"), "new".into());
    repository.write("late.txt", "late\n");
    repository.commit_all("late");
    let before = repository.state();
    let error = repository.edit(edit).await.unwrap_err();
    assert!(error.to_string().contains("changed in the meantime"));
    assert_eq!(repository.state(), before);

    let history = repository.history().await;
    let change = repository
        .changed(history.reword(&repository.sha("HEAD"), "new".into()))
        .await;
    repository.write("later.txt", "later\n");
    repository.commit_all("later");
    let before = repository.state();
    let error = repository.take_back(&change).await.unwrap_err();
    assert!(error.to_string().contains("cannot be undone"), "{error}");
    assert_eq!(repository.state(), before);
}

#[gpui::test]
async fn test_nothing_is_edited_in_a_project_without_trust(cx: &mut TestAppContext) {
    let mut repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    let edit = repository
        .history()
        .await
        .reword(&repository.sha("HEAD"), "new".into());
    repository.git.is_trusted = false;
    let error = repository.edit(edit).await.unwrap_err();
    assert!(error.to_string().contains("not trusted"));
    assert_eq!(repository.subjects(), ["three", "two", "one", "base"]);
}

#[gpui::test]
async fn test_commits_are_found_by_name(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    repository.run(&["tag", "v1", "HEAD~1"]);
    let find = |name| repository.git.commit_in_log(name, &repository.environment);
    let tagged = repository.sha("HEAD~1");
    assert_eq!(find("v1").await.unwrap(), tagged);
    assert_eq!(find(&tagged[..8]).await.unwrap(), tagged);
    assert!(find("nowhere").await.is_err());
    assert!(find("--all").await.is_err());
    repository.run(&["reset", "--quiet", "--hard", "HEAD~1"]);
    let error = find("HEAD@{1}").await.unwrap_err();
    assert!(error.to_string().contains("in no branch or tag"), "{error}");
}

#[test]
fn test_joined_messages_leave_out_the_marks() {
    assert_eq!(
        joined_message(["one\n\nbody\n", "fixup! one", "squash! one\n\nmore"]),
        "one\n\nbody\n\nmore"
    );
}

#[gpui::test]
async fn test_the_last_commit_goes_into_the_one_it_fixes(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    repository.write("one.txt", "one\nfixed\n");
    repository.commit_all("fixup! one\n\na note");
    // Neither an edit nor something staged has a part in this.
    repository.write("two.txt", "two\nunsaved\n");
    repository.write("staged.txt", "staged\n");
    repository.run(&["add", "staged.txt"]);
    let status = repository.status();
    let (target, commit) = (repository.sha("HEAD~3"), repository.sha("HEAD"));

    let history = repository.history().await;
    let change = repository.changed(history.put_into(&target, &commit)).await;
    assert_eq!(repository.subjects(), ["three", "two", "one", "base"]);
    assert_eq!(
        repository
            .run(&["log", "-1", "--format=%B", "HEAD~2"])
            .trim(),
        "one"
    );
    assert_eq!(repository.run(&["show", "HEAD~2:one.txt"]), "one\nfixed");
    assert_eq!(repository.status(), status);
    assert_eq!(repository.read("two.txt"), b"two\nunsaved\n");
    assert!(!change.moves_files);

    repository.take_back(&change).await.unwrap();
    assert_eq!(repository.sha("HEAD"), commit);
    assert_eq!(repository.status(), status);
}

#[gpui::test]
async fn test_a_squash_keeps_what_was_written_for_it(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 1, cx);
    repository.write("three.txt", "three\nmore\n");
    repository.commit_all("squash! three\n\nand more");
    let (target, commit) = (repository.sha("HEAD~1"), repository.sha("HEAD"));
    let history = repository.history().await;
    repository.changed(history.put_into(&target, &commit)).await;
    assert_eq!(repository.subjects(), ["three", "two", "one", "base"]);
    assert_eq!(
        repository.run(&["log", "-1", "--format=%B"]).trim(),
        "three\n\nand more"
    );
}

#[gpui::test]
async fn test_only_the_last_commit_can_be_put_into_another(cx: &mut TestAppContext) {
    let repository = TestRepository::with_commits(&THREE_FILES, 2, cx);
    let state = repository.state();
    let history = repository.history().await;
    let (last, before) = (repository.sha("HEAD"), repository.sha("HEAD~1"));
    let pushed = repository.sha("HEAD~2");
    // Another commit was made in the meantime.
    assert!(history.put_into(&last, &before).is_err());
    assert!(history.put_into(&last, &last).is_err());
    assert!(history.put_into(&pushed, &last).is_err());
    assert_eq!(repository.state(), state);
}
