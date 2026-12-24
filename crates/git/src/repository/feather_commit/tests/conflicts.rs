use super::*;
use crate::repository::feather_commit::conflicts::name_in_merge_message;
use pretty_assertions::assert_eq;

impl TestRepository {
    /// Runs a command that stops at a conflict.
    #[allow(clippy::disallowed_methods)]
    #[track_caller]
    fn run_into_conflict(&self, arguments: &[&str]) {
        let output = std::process::Command::new("git")
            .args(arguments)
            .current_dir(self.directory.path())
            .envs(&self.environment)
            .env("GIT_EDITOR", ":")
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "git {arguments:?} had no conflict"
        );
    }

    async fn conflicts(&self) -> Conflicts {
        self.git.conflicts(&self.environment).await.unwrap()
    }

    async fn contents(&self, file: &ConflictedFile) -> ConflictContents {
        match self
            .git
            .conflict_versions(file, &self.environment)
            .await
            .unwrap()
        {
            ConflictVersions::Loaded(contents) => contents,
            ConflictVersions::TooLong => panic!("the file is short"),
        }
    }

    async fn resolve(&self, path: &str, resolution: ConflictResolution) {
        let conflicts = self.conflicts().await;
        let file = conflicts
            .files
            .iter()
            .find(|file| file.path.as_unix_str() == path)
            .unwrap();
        let outcome = self
            .git
            .resolve_conflict(file, resolution, ExpectedFile::Anything, &self.environment)
            .await
            .unwrap();
        assert_eq!(outcome, ResolveOutcome::Resolved);
    }

    /// `main` and `topic` both change the same line of `file.txt`.
    fn with_two_branches(&self) {
        self.write("file.txt", "one\nbase\nthree\n");
        self.commit_all("base");
        self.run(&["checkout", "--quiet", "-b", "topic"]);
        self.write("file.txt", "one\ntopic\nthree\n");
        self.commit_all("Change on topic");
        self.run(&["checkout", "--quiet", "main"]);
        self.write("file.txt", "one\nmain\nthree\n");
        self.commit_all("Change on main");
    }
}

fn text(content: &Option<Vec<u8>>) -> &str {
    str::from_utf8(content.as_deref().unwrap()).unwrap()
}

#[gpui::test]
async fn the_sides_of_a_merge_are_named_after_the_branches(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.with_two_branches();
    assert!(repository.conflicts().await.files.is_empty());

    repository.run_into_conflict(&["merge", "topic"]);

    let conflicts = repository.conflicts().await;
    assert_eq!(conflicts.operation, Some(UnfinishedOperation::Merge));
    assert!(!conflicts.is_reversed);
    assert_eq!(conflicts.yours.as_deref(), Some("main"));
    assert_eq!(conflicts.theirs.as_deref(), Some("topic"));
    assert_eq!(conflicts.description, "Merging topic into branch main");
    assert_eq!(conflicts.files.len(), 1);
    let file = &conflicts.files[0];
    assert_eq!(file.change(ConflictSide::Yours), SideChange::Modified);
    assert_eq!(file.change(ConflictSide::Theirs), SideChange::Modified);
    let contents = repository.contents(file).await;
    assert_eq!(text(&contents.base), "one\nbase\nthree\n");
    assert_eq!(text(&contents.yours), "one\nmain\nthree\n");
    assert_eq!(text(&contents.theirs), "one\ntopic\nthree\n");
    assert!(text(&contents.working_file).contains("<<<<<<<"));
}

#[gpui::test]
async fn a_rebase_keeps_the_work_of_the_user_on_their_side(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.with_two_branches();
    repository.run(&["checkout", "--quiet", "topic"]);

    repository.run_into_conflict(&["rebase", "main"]);

    let conflicts = repository.conflicts().await;
    assert_eq!(conflicts.operation, Some(UnfinishedOperation::Rebase));
    assert!(conflicts.is_reversed);
    assert_eq!(conflicts.yours.as_deref(), Some("topic"));
    assert_eq!(conflicts.theirs.as_deref(), Some("main"));
    assert!(
        conflicts
            .description
            .starts_with("Rebasing branch topic onto main. Current commit "),
        "{}",
        conflicts.description
    );
    assert!(conflicts.description.ends_with(": Change on topic"));
    let contents = repository.contents(&conflicts.files[0]).await;
    assert_eq!(text(&contents.yours), "one\ntopic\nthree\n");
    assert_eq!(text(&contents.theirs), "one\nmain\nthree\n");

    repository
        .resolve("file.txt", ConflictResolution::Take(ConflictSide::Yours))
        .await;
    assert_eq!(repository.read("file.txt"), b"one\ntopic\nthree\n");
    assert_eq!(repository.run(&["diff", "--name-only"]), "");
    assert!(repository.conflicts().await.files.is_empty());
}

#[gpui::test]
async fn a_stash_with_a_conflict_is_the_other_side(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("file.txt", "base\n");
    repository.commit_all("base");
    repository.write("file.txt", "stashed\n");
    repository.run(&["stash", "--quiet"]);
    repository.write("file.txt", "committed\n");
    repository.commit_all("later");

    repository.run_into_conflict(&["stash", "pop"]);

    let conflicts = repository.conflicts().await;
    assert_eq!(conflicts.operation, None);
    assert_eq!(conflicts.yours.as_deref(), Some("main"));
    assert_eq!(conflicts.theirs.as_deref(), Some("stash"));
    let contents = repository.contents(&conflicts.files[0]).await;
    assert_eq!(text(&contents.yours), "committed\n");
    assert_eq!(text(&contents.theirs), "stashed\n");

    repository
        .resolve("file.txt", ConflictResolution::Take(ConflictSide::Theirs))
        .await;
    assert_eq!(repository.read("file.txt"), b"stashed\n");
    assert_eq!(repository.run(&["status", "--porcelain"]), "M  file.txt");
    assert!(!repository.run(&["stash", "list"]).is_empty());
}

#[gpui::test]
async fn cherry_picks_and_reverts_name_their_commit(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.with_two_branches();
    let picked = repository.run(&["rev-parse", "--short", "topic"]);

    repository.run_into_conflict(&["cherry-pick", "topic"]);
    let conflicts = repository.conflicts().await;
    assert_eq!(conflicts.theirs.as_deref(), Some(picked.as_str()));
    assert_eq!(
        conflicts.description,
        format!("Conflicts during cherry-picking commit {picked}: Change on topic")
    );
    repository.run(&["cherry-pick", "--abort"]);

    repository.write("file.txt", "one\nlater\nthree\n");
    repository.commit_all("Later");
    let reverted = repository.run(&["rev-parse", "--short", "HEAD~1"]);
    repository.run_into_conflict(&["revert", "--no-edit", "HEAD~1"]);
    let conflicts = repository.conflicts().await;
    assert_eq!(
        conflicts.theirs.as_deref(),
        Some(format!("without {reverted}").as_str())
    );
    let contents = repository.contents(&conflicts.files[0]).await;
    assert_eq!(text(&contents.theirs), "one\nbase\nthree\n");
}

#[gpui::test]
async fn a_deleted_file_can_be_kept_or_deleted(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("kept.txt", "base\n");
    repository.write("folder/dropped.txt", "base\n");
    repository.commit_all("base");
    repository.run(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("kept.txt", "topic\n");
    repository.write("folder/dropped.txt", "topic\n");
    repository.commit_all("Change");
    repository.run(&["checkout", "--quiet", "main"]);
    repository.remove("kept.txt");
    repository.remove("folder/dropped.txt");
    repository.commit_all("Delete");
    repository.run_into_conflict(&["merge", "topic"]);

    let conflicts = repository.conflicts().await;
    assert_eq!(conflicts.files.len(), 2);
    for file in &conflicts.files {
        assert_eq!(file.change(ConflictSide::Yours), SideChange::Deleted);
        assert_eq!(file.change(ConflictSide::Theirs), SideChange::Modified);
        let error = repository
            .git
            .resolve_conflict(
                file,
                ConflictResolution::Merged(b"merged\n".to_vec()),
                ExpectedFile::Anything,
                &repository.environment,
            )
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("cannot be merged"));
    }

    repository
        .resolve("kept.txt", ConflictResolution::Take(ConflictSide::Theirs))
        .await;
    repository
        .resolve(
            "folder/dropped.txt",
            ConflictResolution::Take(ConflictSide::Yours),
        )
        .await;
    assert_eq!(repository.read("kept.txt"), b"topic\n");
    assert!(
        !repository
            .directory
            .path()
            .join("folder/dropped.txt")
            .exists()
    );
    assert_eq!(repository.run(&["status", "--porcelain"]), "A  kept.txt");
}

#[gpui::test]
async fn versions_have_the_line_breaks_of_a_checkout(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write(".gitattributes", "*.txt text eol=crlf\n");
    repository.with_two_branches();
    repository.run_into_conflict(&["merge", "topic"]);

    let conflicts = repository.conflicts().await;
    let contents = repository.contents(&conflicts.files[0]).await;
    assert_eq!(text(&contents.yours), "one\r\nmain\r\nthree\r\n");
    repository
        .resolve(
            "file.txt",
            ConflictResolution::Merged(b"one\r\nboth\r\nthree\r\n".to_vec()),
        )
        .await;
    assert_eq!(repository.read("file.txt"), b"one\r\nboth\r\nthree\r\n");
    assert_eq!(
        repository.run(&["cat-file", "blob", ":file.txt"]),
        "one\nboth\nthree"
    );
}

#[gpui::test]
async fn nothing_is_written_when_the_state_changed_meanwhile(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.with_two_branches();
    repository.run_into_conflict(&["merge", "topic"]);
    let conflicts = repository.conflicts().await;
    let file = &conflicts.files[0];
    let seen = repository.contents(file).await.working_file;

    repository.write("file.txt", "edited elsewhere\n");
    let outcome = repository
        .git
        .resolve_conflict(
            file,
            ConflictResolution::Merged(b"merged\n".to_vec()),
            ExpectedFile::Content(seen),
            &repository.environment,
        )
        .await
        .unwrap();
    assert_eq!(outcome, ResolveOutcome::WorkingFileChanged);
    assert_eq!(repository.read("file.txt"), b"edited elsewhere\n");
    assert_eq!(repository.conflicts().await.files.len(), 1);

    repository.run(&["merge", "--abort"]);
    let error = repository
        .git
        .resolve_conflict(
            file,
            ConflictResolution::Merged(b"merged\n".to_vec()),
            ExpectedFile::Anything,
            &repository.environment,
        )
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("not the same any more"));
    assert_eq!(repository.read("file.txt"), b"one\nmain\nthree\n");
}

#[gpui::test]
async fn an_unshelved_change_waits_like_a_stash(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("file.txt", "base\n");
    repository.commit_all("base");
    repository.write("file.txt", "now\n");
    repository.commit_all("now");

    let base = repository
        .git
        .find_version(
            &repo_path("file.txt"),
            |content| content == b"base\n",
            &repository.environment,
        )
        .await
        .unwrap();
    assert_eq!(base.as_deref(), Some(b"base\n".as_slice()));
    repository
        .git
        .record_unshelved_conflicts(
            &[UnshelvedConflict {
                path: repo_path("file.txt"),
                base: b"base\n".to_vec(),
                yours: b"now\n".to_vec(),
                theirs: b"shelved\n".to_vec(),
            }],
            &repository.environment,
        )
        .await
        .unwrap();

    let conflicts = repository.conflicts().await;
    assert_eq!(conflicts.theirs.as_deref(), Some("shelf"));
    let contents = repository.contents(&conflicts.files[0]).await;
    assert_eq!(text(&contents.base), "base\n");
    assert_eq!(text(&contents.theirs), "shelved\n");
    assert_eq!(repository.read("file.txt"), b"now\n");

    repository
        .resolve("file.txt", ConflictResolution::Take(ConflictSide::Yours))
        .await;
    assert_eq!(repository.run(&["status", "--porcelain"]), "");
    assert!(
        !repository
            .directory
            .path()
            .join(".git/feather-unshelved")
            .exists()
    );
}

#[test]
fn the_message_of_a_merge_names_its_branch() {
    for (message, name) in [
        ("Merge branch 'topic'\n\n# Conflicts:\n", Some("topic")),
        ("Merge branch 'topic/a' into main", Some("topic/a")),
        (
            "Merge remote-tracking branch 'origin/main'",
            Some("origin/main"),
        ),
        (
            "Merge branch 'main' of https://example.com/repository",
            Some("main of the remote"),
        ),
        ("Merge tag 'v1.0'", Some("v1.0")),
        ("Merge commit '1234567'", None),
        ("My own words", None),
        ("", None),
    ] {
        assert_eq!(name_in_merge_message(message).as_deref(), name, "{message}");
    }
}

#[gpui::test]
async fn a_resolved_conflict_comes_back_as_it_was(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.with_two_branches();
    repository.run(&["checkout", "--quiet", "topic"]);
    // The sides are the other way round here.
    repository.run_into_conflict(&["rebase", "main"]);
    let unmerged = repository.run(&["ls-files", "--unmerged"]);
    let conflicts = repository.conflicts().await;
    let file = &conflicts.files[0];
    let previous = repository.contents(file).await.working_file;
    let resolve = || {
        repository.git.resolve_conflict_for_now(
            file,
            b"one\nboth\nthree\n".to_vec(),
            previous.clone(),
            &repository.environment,
        )
    };

    let resolved = resolve().await.unwrap().unwrap();
    assert_eq!(repository.read("file.txt"), b"one\nboth\nthree\n");
    assert_eq!(repository.run(&["ls-files", "--unmerged"]), "");
    repository
        .git
        .restore_conflict(&resolved, &repository.environment)
        .await
        .unwrap();
    assert_eq!(repository.run(&["ls-files", "--unmerged"]), unmerged);
    assert_eq!(repository.read("file.txt"), previous.clone().unwrap());

    // Something else that was staged since then is not lost.
    let resolved = resolve().await.unwrap().unwrap();
    repository.write("file.txt", "staged\n");
    repository.run(&["add", "file.txt"]);
    repository.write("file.txt", "one\nboth\nthree\n");
    let staged = repository.run(&["ls-files", "--stage"]);
    repository
        .git
        .restore_conflict(&resolved, &repository.environment)
        .await
        .unwrap_err();
    assert_eq!(repository.run(&["ls-files", "--stage"]), staged);

    // The rebase has gone on.
    repository.run(&["add", "file.txt"]);
    repository.run(&["-c", "core.editor=true", "rebase", "--continue"]);
    let head = repository.run(&["rev-parse", "HEAD"]);
    repository
        .git
        .restore_conflict(&resolved, &repository.environment)
        .await
        .unwrap_err();
    assert_eq!(repository.run(&["rev-parse", "HEAD"]), head);
    assert_eq!(repository.run(&["status", "--porcelain"]), "");
}

#[gpui::test]
async fn what_somebody_else_resolved_meanwhile_stays(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.with_two_branches();
    repository.run_into_conflict(&["merge", "topic"]);
    let conflicts = repository.conflicts().await;
    let file = &conflicts.files[0];
    let previous = repository.contents(file).await.working_file;
    // The same text, resolved in a terminal.
    repository.write("file.txt", "one\nboth\nthree\n");
    repository.run(&["add", "file.txt"]);
    repository
        .git
        .resolve_conflict_for_now(
            file,
            b"one\nboth\nthree\n".to_vec(),
            previous,
            &repository.environment,
        )
        .await
        .unwrap_err();
    assert_eq!(repository.read("file.txt"), b"one\nboth\nthree\n");
}

#[gpui::test]
async fn an_unshelved_change_does_not_replace_what_is_staged(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("file.txt", "base\n");
    repository.commit_all("base");
    repository.write("file.txt", "staged\n");
    repository.run(&["add", "file.txt"]);
    repository.write("file.txt", "now\n");
    let error = repository
        .git
        .record_unshelved_conflicts(
            &[UnshelvedConflict {
                path: repo_path("file.txt"),
                base: b"base\n".to_vec(),
                yours: b"now\n".to_vec(),
                theirs: b"shelved\n".to_vec(),
            }],
            &repository.environment,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("file.txt"), "{error}");
    assert_eq!(repository.run(&["show", ":file.txt"]), "staged");
    assert_eq!(repository.read("file.txt"), b"now\n");
}
