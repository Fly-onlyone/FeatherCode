use crate::{
    feather_log::{LogAuthor, LogDates, LogFilter},
    feather_operations::{
        BranchDeletionPreview, ChangeKind, GitOperation, GitRequest, GitResetMode, GitResponse,
        MergeOption, OperationOutcome, PushPreview, RebaseOption, ResetPreview,
        StoppedOperationKind,
    },
    repository::{
        GRAPH_CHUNK_SIZE, GitRepository, InitialGraphCommitData, LogOrder, LogSource,
        RealGitRepository,
    },
};
use anyhow::Result;
use collections::HashMap;
use gpui::TestAppContext;
use pretty_assertions::assert_eq;
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use tempfile::TempDir;

struct TestRepository {
    path: PathBuf,
    repository: RealGitRepository,
    _directory: TempDir,
}

impl TestRepository {
    fn new(cx: &TestAppContext) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("work tree");
        fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "-b", "main"]);
        Self::open(path, directory, cx)
    }

    fn open(path: PathBuf, directory: TempDir, cx: &TestAppContext) -> Self {
        // The tests must not see the configuration of the person who runs them.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", "");
            std::env::set_var("GIT_CONFIG_SYSTEM", "");
        }
        cx.executor().allow_parking();
        for (key, value) in [
            ("user.name", "Tester"),
            ("user.email", "me@example.com"),
            ("core.autocrlf", "false"),
            ("commit.gpgsign", "false"),
        ] {
            git(&path, &["config", key, value]);
        }
        let repository =
            RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
                .unwrap();
        repository.set_trusted(true);
        Self {
            path,
            repository,
            _directory: directory,
        }
    }

    fn git(&self, arguments: &[&str]) -> String {
        git(&self.path, arguments)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    fn commit(&self, name: &str, text: &str, message: &str) -> String {
        self.write(name, text);
        self.git(&["add", "--all"]);
        self.git(&["commit", "-m", message]);
        self.head()
    }

    fn commit_as(&self, name: &str, text: &str, message: &str, author: &str, date: &str) -> String {
        self.write(name, text);
        self.git(&["add", "--all"]);
        let mut command = command(&self.path);
        run(command
            .args(["commit", "-m", message, "--author", author, "--date", date])
            .env("GIT_COMMITTER_DATE", date));
        self.head()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn subjects(&self) -> Vec<String> {
        lines(&self.git(&["log", "--format=%s"]))
    }

    async fn answer(&self, request: GitRequest) -> Result<GitResponse> {
        self.repository
            .answer_feather_request(request, Arc::new(HashMap::default()))
            .await
    }

    async fn run(&self, operation: GitOperation) -> Result<OperationOutcome> {
        match self.answer(GitRequest::Run(operation)).await? {
            GitResponse::Finished(outcome) => Ok(outcome),
            response => panic!("unexpected response {response:?}"),
        }
    }

    #[track_caller]
    fn assert_nothing_stopped(&self) {
        for name in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "sequencer",
            "rebase-merge",
            "rebase-apply",
        ] {
            assert!(
                !self.path.join(".git").join(name).exists(),
                "{name} is left over"
            );
        }
    }

    async fn log(&self, filter: LogFilter) -> Result<Vec<String>> {
        Ok(self
            .log_commits(filter)
            .await?
            .iter()
            .map(|commit| self.git(&["log", "-1", "--format=%s", &commit.sha.to_string()]))
            .collect())
    }

    async fn log_commits(&self, filter: LogFilter) -> Result<Vec<Arc<InitialGraphCommitData>>> {
        let (sender, receiver) = async_channel::unbounded();
        self.repository
            .initial_graph_data(
                LogSource::Filtered(Arc::new(filter)),
                LogOrder::DateOrder,
                sender,
            )
            .await?;
        let mut commits = Vec::new();
        while let Ok(page) = receiver.recv().await {
            commits.extend(page);
        }
        Ok(commits)
    }
}

#[allow(clippy::disallowed_methods)]
fn command(directory: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_CONFIG_SYSTEM", "")
        .env("GIT_EDITOR", ":");
    command
}

#[track_caller]
#[allow(clippy::disallowed_methods)]
fn run(command: &mut std::process::Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[track_caller]
fn git(directory: &Path, arguments: &[&str]) -> String {
    run(command(directory).args(arguments))
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(String::from).collect()
}

fn text_filter(text: &str) -> LogFilter {
    LogFilter {
        text: text.into(),
        ..LogFilter::default()
    }
}

fn author_filter(author: &str) -> LogFilter {
    LogFilter {
        author: Some(LogAuthor::Matching(author.into())),
        ..LogFilter::default()
    }
}

fn path_filter(path: &str) -> LogFilter {
    LogFilter {
        path: Some(path.into()),
        ..LogFilter::default()
    }
}

/// A `feature` branch whose first commit conflicts with `main` and whose second one does not.
fn repository_with_conflict(cx: &TestAppContext) -> (TestRepository, String, String) {
    let repository = TestRepository::new(cx);
    repository.commit("shared ä.txt", "base\n", "base");
    repository.commit("other.txt", "other\n", "other");
    repository.git(&["switch", "-c", "feature"]);
    let first = repository.commit("shared ä.txt", "feature\n", "feature one");
    let second = repository.commit("feature.txt", "feature\n", "feature two");
    repository.git(&["switch", "main"]);
    repository.commit("shared ä.txt", "main\n", "main change");
    (repository, first, second)
}

/// One history with everything the filters look at.
fn repository_with_history(cx: &TestAppContext) -> TestRepository {
    let repository = TestRepository::new(cx);
    let jose = "José Müller <jose@example.com>";
    let anna = "Anna B. <anna@example.com>";
    let me = "Tester <me@example.com>";
    repository.commit_as(
        "old name ö.txt",
        "1\n2\n3\n4\n5\n",
        "Add the file (first)",
        jose,
        "2024-01-10T12:00:00",
    );
    repository.commit_as(
        "dir [x]/a.txt",
        "a\n",
        "Second Ärger",
        anna,
        "2024-02-10T12:00:00",
    );
    repository.git(&["mv", "old name ö.txt", "new name ö.txt"]);
    repository.commit_as("b.txt", "b\n", "Rename it", me, "2024-03-10T12:00:00");
    repository.git(&["switch", "-c", "topic/ünï"]);
    repository.commit_as(
        "new name ö.txt",
        "1\n2\n3\n4\n5\n6\n",
        "Fix a.b bug",
        jose,
        "2024-04-10T00:00:00",
    );
    repository.git(&["switch", "main"]);
    repository.commit_as("c.txt", "c\n", "fix axb bug", anna, "2024-05-10T12:00:00");
    repository
}

#[gpui::test]
async fn test_log_filters_alone(cx: &mut TestAppContext) {
    let repository = repository_with_history(cx);
    let log = async |filter| repository.log(filter).await.unwrap();

    assert_eq!(
        log(LogFilter::default()).await,
        [
            "fix axb bug",
            "Fix a.b bug",
            "Rename it",
            "Second Ärger",
            "Add the file (first)"
        ]
    );

    // Plain text is not a pattern, and the case counts only on request.
    assert_eq!(log(text_filter("A.B")).await, ["Fix a.b bug"]);
    assert_eq!(log(text_filter("(first)")).await, ["Add the file (first)"]);
    assert_eq!(log(text_filter("Ärger")).await, ["Second Ärger"]);
    assert_eq!(
        log(LogFilter {
            text: "Fix".into(),
            text_is_case_sensitive: true,
            ..LogFilter::default()
        })
        .await,
        ["Fix a.b bug"]
    );
    assert_eq!(
        log(LogFilter {
            text: "^fix a.b".into(),
            text_is_regex: true,
            ..LogFilter::default()
        })
        .await,
        ["fix axb bug", "Fix a.b bug"]
    );

    assert_eq!(
        log(author_filter("josé müller")).await,
        ["Fix a.b bug", "Add the file (first)"]
    );
    assert_eq!(log(author_filter("anna b.")).await.len(), 2);
    assert_eq!(
        log(LogFilter {
            author: Some(LogAuthor::Me),
            ..LogFilter::default()
        })
        .await,
        ["Rename it"]
    );

    assert_eq!(
        log(LogFilter {
            references: vec!["refs/heads/topic/ünï".into()],
            ..LogFilter::default()
        })
        .await,
        [
            "Fix a.b bug",
            "Rename it",
            "Second Ärger",
            "Add the file (first)"
        ]
    );

    let dates = |from: Option<&str>, to: Option<&str>| LogFilter {
        dates: Some(LogDates::Between {
            from: from.map(|date| date.parse().unwrap()),
            to: to.map(|date| date.parse().unwrap()),
        }),
        ..LogFilter::default()
    };
    // Both ends belong to the range, whatever the time of day is now.
    assert_eq!(
        log(dates(Some("2024-02-10"), Some("2024-04-10"))).await,
        ["Fix a.b bug", "Rename it", "Second Ärger"]
    );
    assert_eq!(
        log(dates(None, Some("2024-02-09"))).await,
        ["Add the file (first)"]
    );
    assert_eq!(log(dates(Some("2024-05-01"), None)).await, ["fix axb bug"]);
    assert!(
        log(LogFilter {
            dates: Some(LogDates::LastDays(7)),
            ..LogFilter::default()
        })
        .await
        .is_empty()
    );

    // The history of a file goes on under its old name.
    assert_eq!(
        log(path_filter("new name ö.txt")).await,
        ["Fix a.b bug", "Rename it", "Add the file (first)"]
    );
    // The brackets are a part of the name and not a pattern.
    assert_eq!(log(path_filter("dir [x]")).await, ["Second Ärger"]);
}

#[gpui::test]
async fn test_log_filters_combined(cx: &mut TestAppContext) {
    let repository = repository_with_history(cx);
    let log = async |filter| repository.log(filter).await.unwrap();

    // The commit that renamed the file is by somebody else. The old name must be known anyway.
    assert_eq!(
        log(LogFilter {
            author: Some(LogAuthor::Matching("José".into())),
            path: Some("new name ö.txt".into()),
            dates: Some(LogDates::Between {
                from: None,
                to: Some("2024-04-09".parse().unwrap()),
            }),
            ..LogFilter::default()
        })
        .await,
        ["Add the file (first)"]
    );

    // The author ignores the case, even when the text does not.
    let mut filter = LogFilter {
        text: "Fix".into(),
        text_is_case_sensitive: true,
        author: Some(LogAuthor::Matching("JOSÉ".into())),
        ..LogFilter::default()
    };
    assert_eq!(log(filter.clone()).await, ["Fix a.b bug"]);
    filter.text = "fix".into();
    assert!(log(filter.clone()).await.is_empty());

    // All conditions have to hold.
    filter.text = "Fix".into();
    filter.references = vec!["refs/heads/main".into()];
    assert!(log(filter).await.is_empty());

    assert_eq!(
        log(LogFilter {
            text: "bug".into(),
            references: vec!["refs/heads/main".into(), "refs/heads/topic/ünï".into()],
            dates: Some(LogDates::Between {
                from: Some("2024-05-01".parse().unwrap()),
                to: None,
            }),
            ..LogFilter::default()
        })
        .await,
        ["fix axb bug"]
    );
}

#[gpui::test]
async fn test_log_finds_a_commit_by_its_hash(cx: &mut TestAppContext) {
    let repository = repository_with_history(cx);
    let topic = repository.git(&["rev-parse", "topic/ünï"]);
    repository.commit("d.txt", "d\n", &format!("Go back to {topic}"));

    // The commit itself comes first, then the messages that mention it.
    assert_eq!(
        repository.log(text_filter(&topic[..10])).await.unwrap(),
        ["Fix a.b bug".to_string(), format!("Go back to {topic}")]
    );

    let mut filter = text_filter(&topic);
    filter.references = vec!["refs/heads/main".into()];
    assert_eq!(
        repository.log(filter).await.unwrap(),
        [format!("Go back to {topic}")]
    );

    let mut filter = text_filter(&topic);
    filter.author = Some(LogAuthor::Matching("Anna".into()));
    assert!(repository.log(filter).await.unwrap().is_empty());
}

#[gpui::test]
async fn test_only_a_complete_log_has_parents(cx: &mut TestAppContext) {
    let repository = repository_with_history(cx);

    let complete = repository
        .log_commits(LogFilter {
            references: vec!["refs/heads/main".into()],
            ..LogFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(complete[0].parents.as_slice(), [complete[1].sha]);
    assert_eq!(complete[0].ref_names, ["HEAD -> main"]);

    let simplified = repository.log_commits(text_filter("bug")).await.unwrap();
    assert_eq!(simplified.len(), 2);
    assert!(simplified.iter().all(|commit| commit.parents.is_empty()));
    assert_eq!(simplified[0].ref_names, ["HEAD -> main"]);
}

#[gpui::test]
async fn test_log_errors_are_plain(cx: &mut TestAppContext) {
    let repository = repository_with_history(cx);

    let error = repository
        .log(LogFilter {
            text: "(".into(),
            text_is_regex: true,
            ..LogFilter::default()
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("The regular expression is not valid"),
        "{error}"
    );

    let error = repository
        .log(LogFilter {
            references: vec!["refs/heads/gone".into()],
            ..LogFilter::default()
        })
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(error, "'refs/heads/gone' does not exist any more");
}

#[gpui::test]
async fn test_log_of_a_repository_without_a_commit(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    assert!(
        repository
            .log(author_filter("anybody"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[allow(clippy::disallowed_methods)]
fn import_commits(repository: &TestRepository, count: usize) {
    let mut import = String::new();
    for index in 0..count {
        let message = format!("commit {index}");
        import.push_str(&format!(
            "commit refs/heads/main\ncommitter Tester <me@example.com> {} +0000\ndata {}\n{message}\n\n",
            1_700_000_000 + index,
            message.len(),
        ));
    }
    let mut process = command(&repository.path)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(import.as_bytes())
        .unwrap();
    assert!(process.wait().unwrap().success());
}

#[gpui::test]
async fn test_a_branch_of_another_repository_is_no_error(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    import_commits(&repository, 3);
    let count = async |references: &[&str], path: Option<&str>, may_be_missing: bool| {
        let filter = LogFilter {
            references: references.iter().map(ToString::to_string).collect(),
            references_may_be_missing: may_be_missing,
            path: path.map(String::from),
            ..LogFilter::default()
        };
        let commits = repository.log_commits(filter).await;
        commits
            .map(|commits| {
                // The dates order the commits of several repositories.
                assert!(commits.iter().all(|commit| commit.commit_time > 0));
                commits.len()
            })
            .ok()
    };
    let (main, elsewhere) = ("refs/heads/main", "refs/heads/elsewhere");
    assert_eq!(count(&[main, elsewhere], None, true).await, Some(3));
    // Without any of its branches a repository has nothing to show, and not everything.
    assert_eq!(count(&[elsewhere], None, true).await, Some(0));
    assert_eq!(count(&[elsewhere], Some("a.txt"), true).await, Some(0));
    assert_eq!(count(&[elsewhere], None, false).await, None);
}

#[gpui::test]
async fn test_long_log_arrives_in_pages(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    import_commits(&repository, 2 * GRAPH_CHUNK_SIZE + 500);

    for filter in [
        LogFilter {
            references: vec!["refs/heads/main".into()],
            ..LogFilter::default()
        },
        author_filter("Tester"),
    ] {
        let (sender, receiver) = async_channel::unbounded();
        repository
            .repository
            .initial_graph_data(
                LogSource::Filtered(Arc::new(filter)),
                LogOrder::DateOrder,
                sender,
            )
            .await
            .unwrap();
        let mut pages = Vec::new();
        while let Ok(page) = receiver.recv().await {
            pages.push(page);
        }
        assert!(pages.len() >= 3);
        assert!(pages.iter().all(|page| page.len() <= GRAPH_CHUNK_SIZE));
        let commits = pages
            .iter()
            .flatten()
            .map(|commit| commit.sha.to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            commits,
            lines(&repository.git(&["log", "--format=%H", "main"]))
        );
    }
}

#[gpui::test]
async fn test_log_ends_when_nobody_wants_it(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    import_commits(&repository, 5 * GRAPH_CHUNK_SIZE);

    let (sender, receiver) = async_channel::bounded(1);
    let load = repository.repository.initial_graph_data(
        LogSource::Filtered(Arc::new(author_filter("Tester"))),
        LogOrder::DateOrder,
        sender,
    );
    let take_one_page = async move { receiver.recv().await.unwrap().len() };
    // The receiver goes away after the first page. The load must not wait for it forever.
    let (result, first_page) = futures::join!(load, take_one_page);
    result.unwrap();
    assert!(first_page > 0);
}

#[gpui::test]
async fn test_check_out(cx: &mut TestAppContext) {
    let (repository, first, _) = repository_with_conflict(cx);

    repository
        .run(GitOperation::CheckOutBranch {
            reference: "refs/heads/feature".into(),
        })
        .await
        .unwrap();
    assert_eq!(repository.git(&["branch", "--show-current"]), "feature");

    repository
        .run(GitOperation::CheckOutCommit {
            commit: first.clone(),
        })
        .await
        .unwrap();
    assert_eq!(repository.git(&["branch", "--show-current"]), "");
    assert_eq!(repository.head(), first);
}

#[gpui::test]
async fn test_check_out_a_remote_branch(cx: &mut TestAppContext) {
    let (origin, _, second) = repository_with_conflict(cx);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("clone");
    git(
        directory.path(),
        &[
            "clone",
            "--origin",
            "company/main",
            origin.path.to_str().unwrap(),
            path.to_str().unwrap(),
        ],
    );
    let clone = TestRepository::open(path, directory, cx);

    let check_out = GitOperation::CheckOutBranch {
        reference: "refs/remotes/company/main/feature".into(),
    };
    clone.run(check_out.clone()).await.unwrap();
    assert_eq!(clone.git(&["branch", "--show-current"]), "feature");
    assert_eq!(clone.head(), second);
    assert_eq!(
        clone.git(&["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "company/main/feature"
    );

    // The local branch exists now, and is taken as it is.
    let local = clone.commit("local.txt", "local\n", "local");
    clone.git(&["switch", "main"]);
    clone.run(check_out).await.unwrap();
    assert_eq!(clone.head(), local);
}

#[gpui::test]
async fn test_uncommitted_changes_are_not_overwritten(cx: &mut TestAppContext) {
    let (repository, first, _) = repository_with_conflict(cx);
    let head = repository.head();
    repository.write("shared ä.txt", "not committed\n");
    repository.write("other.txt", "not in the way\n");

    let assert_refused = async |operation: GitOperation, expected: &[&str]| {
        match repository.run(operation.clone()).await.unwrap() {
            OperationOutcome::WouldOverwrite { files, .. } => {
                assert_eq!(files, expected, "{operation:?}")
            }
            outcome => panic!("{operation:?}: {outcome:?}"),
        }
        assert_eq!(repository.head(), head);
        assert_eq!(repository.read("shared ä.txt"), "not committed\n");
        repository.assert_nothing_stopped();
    };
    let check_out = GitOperation::CheckOutBranch {
        reference: "refs/heads/feature".into(),
    };
    for operation in [
        check_out.clone(),
        GitOperation::CherryPick {
            commits: vec![first],
        },
        GitOperation::Merge {
            reference: "refs/heads/feature".into(),
        },
        GitOperation::Reset {
            commit: "HEAD~1".into(),
            mode: GitResetMode::Keep,
        },
    ] {
        assert_refused(operation, &["shared ä.txt"]).await;
    }
    // Git names no file here, so all of them are in the way.
    assert_refused(
        GitOperation::Rebase {
            onto: "refs/heads/feature".into(),
        },
        &["other.txt", "shared ä.txt"],
    )
    .await;

    repository.git(&["restore", "shared ä.txt"]);
    repository.write("feature.txt", "untracked\n");
    match repository.run(check_out).await.unwrap() {
        OperationOutcome::WouldOverwrite { files, .. } => assert_eq!(files, ["feature.txt"]),
        outcome => panic!("{outcome:?}"),
    }
    assert_eq!(repository.read("feature.txt"), "untracked\n");
}

#[gpui::test]
async fn test_create_and_rename_branch(cx: &mut TestAppContext) {
    let (repository, first, _) = repository_with_conflict(cx);

    repository
        .run(GitOperation::CreateBranch {
            name: "neu/ünï".into(),
            start: first.clone(),
            check_out: false,
        })
        .await
        .unwrap();
    assert_eq!(repository.git(&["rev-parse", "neu/ünï"]), first);
    assert_eq!(repository.git(&["branch", "--show-current"]), "main");

    repository
        .run(GitOperation::CreateBranch {
            name: "second".into(),
            start: first.clone(),
            check_out: true,
        })
        .await
        .unwrap();
    assert_eq!(repository.git(&["branch", "--show-current"]), "second");
    assert_eq!(repository.head(), first);

    repository
        .run(GitOperation::RenameBranch {
            name: "second".into(),
            new_name: "third".into(),
        })
        .await
        .unwrap();
    assert_eq!(repository.git(&["branch", "--show-current"]), "third");

    for name in ["bad..name", "with space", "-d", "@{-1}", ""] {
        let error = repository
            .run(GitOperation::CreateBranch {
                name: name.into(),
                start: first.clone(),
                check_out: false,
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("is not a valid name"), "{error}");
    }
    let error = repository
        .run(GitOperation::RenameBranch {
            name: "third".into(),
            new_name: "main".into(),
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error}");
}

#[gpui::test]
async fn test_delete_branch(cx: &mut TestAppContext) {
    let (repository, _, _) = repository_with_conflict(cx);
    repository.git(&["branch", "merged", "HEAD~1"]);
    let preview = async |name: &str| match repository
        .answer(GitRequest::BranchDeletionPreview { name: name.into() })
        .await
        .unwrap()
    {
        GitResponse::BranchDeletionPreview(preview) => preview,
        response => panic!("{response:?}"),
    };
    let delete = async |name: &str, even_if_unmerged| {
        repository
            .run(GitOperation::DeleteBranch {
                name: name.into(),
                even_if_unmerged,
            })
            .await
    };

    assert_eq!(
        preview("merged").await,
        BranchDeletionPreview {
            is_merged: true,
            lost_commits: 0
        }
    );
    delete("merged", false).await.unwrap();

    assert_eq!(
        preview("feature").await,
        BranchDeletionPreview {
            is_merged: false,
            lost_commits: 2
        }
    );
    let error = delete("feature", false).await.unwrap_err();
    assert!(error.to_string().contains("not fully merged"), "{error}");
    assert_eq!(repository.git(&["branch", "--list", "feature"]), "feature");

    // Another branch still has the commits.
    repository.git(&["branch", "copy", "feature"]);
    assert_eq!(preview("feature").await.lost_commits, 0);
    delete("feature", true).await.unwrap();
    assert_eq!(repository.git(&["branch", "--list", "feature"]), "");

    assert!(delete("main", true).await.is_err());
}

#[gpui::test]
async fn test_cherry_pick_several_commits_in_order(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.commit("a.txt", "a\n", "base");
    repository.git(&["switch", "-c", "feature"]);
    let first = repository.commit("b.txt", "1\n", "one");
    let second = repository.commit("b.txt", "2\n", "two");
    repository.git(&["switch", "main"]);
    repository.write("a.txt", "uncommitted\n");

    let outcome = repository
        .run(GitOperation::CherryPick {
            commits: vec![first, second],
        })
        .await
        .unwrap();
    assert!(matches!(outcome, OperationOutcome::Done { .. }));
    assert_eq!(repository.subjects(), ["two", "one", "base"]);
    assert_eq!(repository.read("b.txt"), "2\n");
    assert_eq!(repository.read("a.txt"), "uncommitted\n");
}

#[gpui::test]
async fn test_cherry_pick_a_merge(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.commit("a.txt", "a\n", "base");
    repository.git(&["branch", "target"]);
    repository.git(&["switch", "-c", "feature"]);
    repository.commit("b.txt", "b\n", "feature");
    repository.git(&["switch", "main"]);
    repository.commit("c.txt", "c\n", "main");
    repository.git(&["merge", "--no-edit", "feature"]);
    let merge = repository.head();
    repository.git(&["switch", "target"]);

    repository
        .run(GitOperation::CherryPick {
            commits: vec![merge],
        })
        .await
        .unwrap();
    // Only what the merge brought into its branch.
    assert_eq!(repository.read("b.txt"), "b\n");
    assert!(!repository.path.join("c.txt").exists());
}

#[gpui::test]
async fn test_cherry_pick_with_a_conflict(cx: &mut TestAppContext) {
    let (repository, first, second) = repository_with_conflict(cx);
    let head = repository.head();
    let pick = GitOperation::CherryPick {
        commits: vec![first, second],
    };

    repository.write("other.txt", "uncommitted\n");
    let OperationOutcome::Stopped { operation, .. } = repository.run(pick.clone()).await.unwrap()
    else {
        panic!("the conflict did not stop the cherry-pick");
    };
    assert_eq!(operation.kind, StoppedOperationKind::CherryPick);
    assert_eq!(operation.commit.as_deref(), Some("feature one"));
    assert_eq!(operation.remaining, 1);
    assert_eq!(operation.conflicted_files, ["shared ä.txt"]);
    assert!(operation.can_skip);
    assert_eq!(
        repository
            .answer(GitRequest::StoppedOperation)
            .await
            .unwrap(),
        GitResponse::StoppedOperation(Some(operation))
    );

    // Nothing else starts in between.
    let error = repository.run(pick.clone()).await.unwrap_err();
    assert!(error.to_string().contains("not finished yet"), "{error}");

    // The conflict markers are still there.
    assert_eq!(
        repository.run(GitOperation::Continue).await.unwrap(),
        OperationOutcome::StillInConflict {
            files: vec!["shared ä.txt".into()]
        }
    );

    repository.run(GitOperation::Abort).await.unwrap();
    assert_eq!(repository.head(), head);
    assert_eq!(repository.read("shared ä.txt"), "main\n");
    assert_eq!(repository.read("other.txt"), "uncommitted\n");
    repository.assert_nothing_stopped();

    repository.run(pick.clone()).await.unwrap();
    repository.write("shared ä.txt", "both\n");
    let outcome = repository.run(GitOperation::Continue).await.unwrap();
    assert!(
        matches!(outcome, OperationOutcome::Done { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        repository.subjects()[..3],
        ["feature two", "feature one", "main change"]
    );
    assert_eq!(repository.read("shared ä.txt"), "both\n");
    repository.assert_nothing_stopped();

    repository.git(&["reset", "--hard", &head]);
    repository.run(pick).await.unwrap();
    repository.run(GitOperation::Skip).await.unwrap();
    assert_eq!(repository.subjects()[..2], ["feature two", "main change"]);
    repository.assert_nothing_stopped();

    // A commit that is there already leaves nothing to commit, which only "Skip" ends.
    let picked = repository.head();
    let OperationOutcome::Stopped { operation, message } = repository
        .run(GitOperation::CherryPick {
            commits: vec![picked],
        })
        .await
        .unwrap()
    else {
        panic!("an empty cherry-pick did not stop");
    };
    assert!(operation.conflicted_files.is_empty());
    assert!(message.contains("empty"), "{message}");
    repository.run(GitOperation::Skip).await.unwrap();
    repository.assert_nothing_stopped();
}

#[gpui::test]
async fn test_conflict_over_a_deleted_file_needs_a_decision(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.commit("a.txt", "a\n", "base");
    repository.git(&["switch", "-c", "feature"]);
    let change = repository.commit("a.txt", "changed\n", "change");
    repository.git(&["switch", "main"]);
    repository.git(&["rm", "a.txt"]);
    repository.commit("b.txt", "b\n", "delete");

    repository
        .run(GitOperation::CherryPick {
            commits: vec![change],
        })
        .await
        .unwrap();
    // The file has no conflict markers, but nobody said yet whether it stays.
    assert_eq!(
        repository.run(GitOperation::Continue).await.unwrap(),
        OperationOutcome::StillInConflict {
            files: vec!["a.txt".into()]
        }
    );
    repository
        .run(GitOperation::MarkResolved {
            path: "a.txt".into(),
        })
        .await
        .unwrap();
    repository.run(GitOperation::Continue).await.unwrap();
    assert_eq!(repository.read("a.txt"), "changed\n");
    assert_eq!(repository.subjects()[0], "change");
}

#[gpui::test]
async fn test_revert(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.commit("a.txt", "1\n", "one");
    let second = repository.commit("a.txt", "2\n", "two");
    let third = repository.commit("a.txt", "3\n", "three");
    let head = repository.head();

    let outcome = repository
        .run(GitOperation::Revert {
            commits: vec![second.clone()],
        })
        .await
        .unwrap();
    let OperationOutcome::Stopped { operation, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(operation.kind, StoppedOperationKind::Revert);
    assert_eq!(operation.commit.as_deref(), Some("two"));
    repository.run(GitOperation::Abort).await.unwrap();
    assert_eq!(repository.head(), head);
    assert_eq!(repository.read("a.txt"), "3\n");
    repository.assert_nothing_stopped();

    // Newest first there is no conflict.
    repository
        .run(GitOperation::Revert {
            commits: vec![third, second.clone()],
        })
        .await
        .unwrap();
    assert_eq!(repository.read("a.txt"), "1\n");
    assert_eq!(
        repository.subjects()[..2],
        ["Revert \"two\"", "Revert \"three\""]
    );

    // It is reverted already, which is no failure.
    let outcome = repository
        .run(GitOperation::Revert {
            commits: vec![second.clone()],
        })
        .await
        .unwrap();
    assert!(
        matches!(outcome, OperationOutcome::Done { .. }),
        "{outcome:?}"
    );
    repository.assert_nothing_stopped();

    repository.commit("a.txt", "4\n", "four");
    repository
        .run(GitOperation::Revert {
            commits: vec![second],
        })
        .await
        .unwrap();
    repository.write("a.txt", "resolved\n");
    repository.run(GitOperation::Continue).await.unwrap();
    assert_eq!(repository.read("a.txt"), "resolved\n");
    repository.assert_nothing_stopped();
}

#[gpui::test]
async fn test_merge(cx: &mut TestAppContext) {
    let (repository, _, _) = repository_with_conflict(cx);
    let head = repository.head();
    let merge = GitOperation::Merge {
        reference: "refs/heads/feature".into(),
    };

    let OperationOutcome::Stopped { operation, .. } = repository.run(merge.clone()).await.unwrap()
    else {
        panic!("the conflict did not stop the merge");
    };
    assert_eq!(operation.kind, StoppedOperationKind::Merge);
    assert_eq!(operation.conflicted_files, ["shared ä.txt"]);
    assert!(!operation.can_skip);
    assert!(repository.run(GitOperation::Skip).await.is_err());
    repository.run(GitOperation::Abort).await.unwrap();
    assert_eq!(repository.head(), head);
    assert_eq!(repository.git(&["status", "--porcelain"]), "");
    repository.assert_nothing_stopped();

    repository.run(merge).await.unwrap();
    repository.write("shared ä.txt", "both\n");
    repository.run(GitOperation::Continue).await.unwrap();
    assert_eq!(repository.subjects()[0], "Merge branch 'feature'");
    assert_eq!(
        repository.git(&["rev-list", "--merges", "--count", "HEAD"]),
        "1"
    );
    repository.assert_nothing_stopped();
    assert!(repository.run(GitOperation::Abort).await.is_err());
}

#[gpui::test]
async fn test_rebase(cx: &mut TestAppContext) {
    let (repository, _, second) = repository_with_conflict(cx);
    repository.git(&["switch", "feature"]);
    let rebase = GitOperation::Rebase {
        onto: "refs/heads/main".into(),
    };

    let OperationOutcome::Stopped { operation, .. } = repository.run(rebase.clone()).await.unwrap()
    else {
        panic!("the conflict did not stop the rebase");
    };
    assert_eq!(operation.kind, StoppedOperationKind::Rebase);
    assert_eq!(operation.commit.as_deref(), Some("feature one"));
    assert_eq!(operation.remaining, 1);
    repository.run(GitOperation::Abort).await.unwrap();
    assert_eq!(repository.head(), second);
    assert_eq!(repository.git(&["branch", "--show-current"]), "feature");
    repository.assert_nothing_stopped();

    repository.run(rebase.clone()).await.unwrap();
    repository.write("shared ä.txt", "both\n");
    repository.run(GitOperation::Continue).await.unwrap();
    assert_eq!(
        repository.subjects(),
        ["feature two", "feature one", "main change", "other", "base"]
    );
    assert_eq!(repository.git(&["branch", "--show-current"]), "feature");
    repository.assert_nothing_stopped();

    repository.git(&["reset", "--hard", &second]);
    repository.run(rebase).await.unwrap();
    repository.run(GitOperation::Skip).await.unwrap();
    assert_eq!(
        repository.subjects(),
        ["feature two", "main change", "other", "base"]
    );
}

#[gpui::test]
async fn test_reset_modes_with_uncommitted_work(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    let first = repository.commit("a.txt", "1\n", "one");
    repository.commit("u.txt", "in the first commits\n", "two");
    let second = repository.head();
    repository.git(&["rm", "u.txt"]);
    let third = repository.commit("b.txt", "3\n", "three");
    let prepare = || {
        repository.git(&["reset", "--hard", &third]);
        repository.write("a.txt", "uncommitted\n");
    };
    let reset = async |commit: &str, mode| {
        repository
            .run(GitOperation::Reset {
                commit: commit.into(),
                mode,
            })
            .await
            .unwrap()
    };

    prepare();
    reset(&second, GitResetMode::Soft).await;
    assert_eq!(repository.head(), second);
    assert_eq!(repository.read("a.txt"), "uncommitted\n");
    assert_eq!(
        repository.git(&["diff", "--cached", "--name-only"]),
        "b.txt\nu.txt"
    );

    prepare();
    reset(&second, GitResetMode::Mixed).await;
    assert_eq!(repository.head(), second);
    assert_eq!(repository.read("a.txt"), "uncommitted\n");
    assert_eq!(repository.read("b.txt"), "3\n");
    assert_eq!(repository.git(&["diff", "--cached", "--name-only"]), "");

    prepare();
    reset(&second, GitResetMode::Keep).await;
    assert_eq!(repository.head(), second);
    assert_eq!(repository.read("a.txt"), "uncommitted\n");
    assert!(!repository.path.join("b.txt").exists());

    prepare();
    repository.write("u.txt", "untracked, and in the way\n");
    repository.write("notes.txt", "untracked\n");
    let preview = repository
        .answer(GitRequest::ResetPreview {
            commit: second.clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        preview,
        GitResponse::ResetPreview(ResetPreview {
            lost_files: vec!["a.txt".into(), "u.txt".into()],
            removed_commits: 1,
        })
    );
    reset(&second, GitResetMode::Hard).await;
    assert_eq!(repository.read("a.txt"), "1\n");
    assert_eq!(repository.read("u.txt"), "in the first commits\n");
    assert_eq!(repository.read("notes.txt"), "untracked\n");

    let preview = repository
        .answer(GitRequest::ResetPreview { commit: first })
        .await
        .unwrap();
    assert_eq!(
        preview,
        GitResponse::ResetPreview(ResetPreview {
            lost_files: vec![],
            removed_commits: 1,
        })
    );
}

#[gpui::test]
async fn test_push_preview_and_fast_forward(cx: &mut TestAppContext) {
    let origin = TestRepository::new(cx);
    origin.commit("a.txt", "1\n", "one");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("clone");
    git(
        directory.path(),
        &[
            "clone",
            origin.path.to_str().unwrap(),
            path.to_str().unwrap(),
        ],
    );
    let clone = TestRepository::open(path, directory, cx);
    let preview = async |commit: &str| match clone
        .answer(GitRequest::PushPreview {
            commit: commit.into(),
        })
        .await
        .unwrap()
    {
        GitResponse::PushPreview(preview) => preview,
        response => panic!("{response:?}"),
    };

    assert_eq!(
        preview("HEAD").await,
        PushPreview::AlreadyPushed {
            upstream: "origin/main".into()
        }
    );
    let second = clone.commit("a.txt", "2\n", "two");
    let third = clone.commit("a.txt", "3\n", "three");
    assert_eq!(
        preview(&second).await,
        PushPreview::Ready {
            branch: "main".into(),
            remote: "origin".into(),
            remote_branch: "main".into(),
            commits: 1,
        }
    );

    clone.git(&["branch", "elsewhere"]);
    clone.git(&["reset", "--hard", &second]);
    assert_eq!(
        preview(&third).await,
        PushPreview::NotInBranch {
            branch: "main".into()
        }
    );

    origin.commit("b.txt", "b\n", "in the origin");
    clone.git(&["fetch"]);
    assert_eq!(
        preview(&second).await,
        PushPreview::NotFastForward {
            upstream: "origin/main".into()
        }
    );
    clone.git(&["switch", "elsewhere"]);
    assert_eq!(
        preview("HEAD").await,
        PushPreview::NoUpstream {
            branch: "elsewhere".into()
        }
    );
    clone.git(&["checkout", "--detach"]);
    assert_eq!(preview("HEAD").await, PushPreview::NoBranch);

    let update = GitOperation::FastForwardBranch {
        name: "main".into(),
        reference: "refs/remotes/origin/main".into(),
    };
    let error = clone.run(update.clone()).await.unwrap_err();
    assert!(error.to_string().contains("commits of its own"), "{error}");
    clone.git(&["branch", "--force", "main", "origin/main~1"]);
    clone.run(update).await.unwrap();
    assert_eq!(
        clone.git(&["rev-parse", "main"]),
        clone.git(&["rev-parse", "origin/main"])
    );
}

#[gpui::test]
async fn test_changed_files_and_comparison(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    let first = repository.commit("a.txt", "1\n", "one");
    repository.write("gone.txt", "only for a while\n");
    let second = repository.commit("ä b.txt", "new\n", "two");
    repository.git(&["rm", "gone.txt"]);
    fs::write(repository.path.join("image.bin"), [0, 1, 2, 0]).unwrap();
    let third = repository.commit("a.txt", "3\n", "three");

    let GitResponse::ChangedFiles(files) = repository
        .answer(GitRequest::ChangedFiles {
            commits: vec![third.clone(), second],
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(
        files
            .iter()
            .map(|file| (file.path.as_str(), file.kind, file.commits.len()))
            .collect::<Vec<_>>(),
        [
            ("a.txt", ChangeKind::Modified, 1),
            ("image.bin", ChangeKind::Added, 1),
            ("ä b.txt", ChangeKind::Added, 1),
        ]
    );

    let compare = async |from: &str, to: Option<&str>| match repository
        .answer(GitRequest::Compare {
            from: from.into(),
            to: to.map(String::from),
        })
        .await
        .unwrap()
    {
        GitResponse::Comparison(files) => files,
        response => panic!("{response:?}"),
    };
    let files = compare(&first, Some(&third)).await;
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].path, "a.txt");
    assert_eq!(files[0].old_text.as_deref(), Some("1\n"));
    assert_eq!(files[0].new_text.as_deref(), Some("3\n"));
    assert!(files[1].is_binary);
    assert_eq!(files[2].old_text, None);

    repository.write("a.txt", "on the disk\n");
    fs::remove_file(repository.path.join("ä b.txt")).unwrap();
    let files = compare(&third, None).await;
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].new_text.as_deref(), Some("on the disk\n"));
    assert_eq!(files[1].new_text, None);
    assert_eq!(files[1].old_text.as_deref(), Some("new\n"));
}

#[gpui::test]
async fn test_merge_with_the_options_of_its_dialog(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.commit("a.txt", "a\n", "base");
    repository.git(&["switch", "-c", "feature"]);
    repository.commit("b.txt", "b\n", "feature work");
    repository.git(&["switch", "main"]);
    let head = repository.head();
    let merge = |options: Vec<MergeOption>, message: Option<&str>| GitOperation::MergeWith {
        reference: "feature".into(),
        options,
        message: message.map(String::from),
    };

    repository
        .run(merge(vec![MergeOption::Squash], None))
        .await
        .unwrap();
    assert_eq!(repository.head(), head);
    assert_eq!(repository.git(&["status", "--porcelain"]), "A  b.txt");
    repository.git(&["reset", "--hard", "--quiet"]);

    repository
        .run(merge(
            vec![MergeOption::NoFastForward],
            Some("Take the feature"),
        ))
        .await
        .unwrap();
    assert_eq!(repository.subjects()[0], "Take the feature");
    assert_eq!(
        repository.git(&["rev-list", "--merges", "--count", "HEAD"]),
        "1"
    );
}

#[gpui::test]
async fn test_rebase_onto_another_base(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.commit("a.txt", "a\n", "base");
    repository.git(&["switch", "-c", "old"]);
    repository.commit("old.txt", "old\n", "on old");
    repository.git(&["switch", "-c", "feature"]);
    repository.commit("feature.txt", "feature\n", "feature work");
    repository.git(&["switch", "main"]);

    repository
        .run(GitOperation::RebaseWith {
            upstream: "old".into(),
            onto: Some("main".into()),
            branch: Some("feature".into()),
            options: vec![RebaseOption::KeepEmpty],
        })
        .await
        .unwrap();
    assert_eq!(repository.subjects(), ["feature work", "base"]);
    assert_eq!(repository.git(&["branch", "--show-current"]), "feature");

    let option = GitOperation::RebaseWith {
        upstream: "--exec=echo".into(),
        onto: None,
        branch: None,
        options: Vec::new(),
    };
    assert!(repository.run(option).await.is_err());
}

#[gpui::test]
async fn test_recent_branches_revisions_and_tags(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    let first = repository.commit("a.txt", "a\n", "base");
    for branch in ["one", "two", "gone"] {
        repository.git(&["switch", "-c", branch]);
    }
    repository.git(&["switch", "one"]);
    repository.git(&["switch", "main"]);
    repository.git(&["branch", "-D", "gone"]);
    let GitResponse::RecentBranches(recent) =
        repository.answer(GitRequest::RecentBranches).await.unwrap()
    else {
        panic!("no recent branches");
    };
    assert_eq!(recent, ["one", "two"]);

    repository.git(&["tag", "v1"]);
    let resolve = |revision: &str| GitRequest::ResolveRevision {
        revision: revision.into(),
    };
    assert_eq!(
        repository.answer(resolve("v1")).await.unwrap(),
        GitResponse::Revision(first)
    );
    assert!(repository.answer(resolve("nothing")).await.is_err());
    assert!(repository.answer(resolve("--all")).await.is_err());

    repository
        .run(GitOperation::DeleteTag { name: "v1".into() })
        .await
        .unwrap();
    assert_eq!(repository.git(&["tag"]), "");
}

#[gpui::test]
async fn test_log_without_merged_commits_and_without_merges(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.commit("a.txt", "a\n", "base");
    repository.git(&["switch", "-c", "side"]);
    repository.commit("side.txt", "side\n", "side");
    repository.git(&["switch", "main"]);
    repository.commit("main.txt", "main\n", "main");
    repository.git(&["merge", "--no-edit", "-m", "merge side", "side"]);
    // The log starts at every branch, so a branch that is still there shows its own commits.
    repository.git(&["branch", "--delete", "side"]);

    let first_parent = LogFilter {
        first_parent: true,
        ..LogFilter::default()
    };
    assert!(!first_parent.is_empty() && !first_parent.is_simplified());
    let commits = repository.log_commits(first_parent.clone()).await.unwrap();
    // A second parent is not in the log, so no line may lead to it.
    assert!(commits.iter().all(|commit| commit.parents.len() <= 1));
    assert_eq!(
        repository.log(first_parent).await.unwrap(),
        ["merge side", "main", "base"]
    );

    let no_merges = LogFilter {
        no_merges: true,
        ..LogFilter::default()
    };
    assert!(no_merges.is_simplified());
    let mut subjects = repository.log(no_merges).await.unwrap();
    subjects.sort();
    assert_eq!(subjects, ["base", "main", "side"]);
}

#[gpui::test]
async fn test_a_rebase_that_stops_again_is_not_finished(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.commit("a.txt", "a\n", "base");
    for name in ["one", "two"] {
        repository.commit(&format!("{name}.txt"), name, name);
    }
    repository.git(&[
        "-c",
        "sequence.editor=sed -i s/^pick/edit/",
        "rebase",
        "--interactive",
        "HEAD~2",
    ]);
    let outcome = repository.run(GitOperation::Continue).await.unwrap();
    let OperationOutcome::Stopped { operation, .. } = outcome else {
        panic!("expected a stop instead of {outcome:?}");
    };
    assert_eq!(operation.kind, StoppedOperationKind::Rebase);
    assert!(operation.conflicted_files.is_empty());
    assert!(matches!(
        repository.run(GitOperation::Continue).await.unwrap(),
        OperationOutcome::Done { .. }
    ));
}
