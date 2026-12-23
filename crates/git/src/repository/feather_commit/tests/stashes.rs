use super::*;
use pretty_assertions::assert_eq;

impl TestRepository {
    fn with_base(cx: &mut TestAppContext) -> Self {
        let this = Self::new(cx);
        this.write("a.txt", "base\n");
        this.commit_all("base");
        this
    }

    async fn stash(&self, stash: NewStash) -> String {
        self.git
            .stash_changes(&stash, &self.environment)
            .await
            .unwrap();
        self.stash_at(0)
    }

    #[track_caller]
    fn stash_at(&self, position: usize) -> String {
        self.run(&["rev-parse", &format!("stash@{{{position}}}")])
    }

    #[track_caller]
    fn stash_messages(&self) -> Vec<String> {
        self.run(&["stash", "list", "--format=%gs"])
            .lines()
            .map(str::to_string)
            .collect()
    }
}

fn named(message: &str) -> NewStash {
    NewStash {
        message: message.into(),
        ..NewStash::default()
    }
}

#[gpui::test]
async fn test_a_stash_lists_its_files_and_comes_back(cx: &mut TestAppContext) {
    let repository = TestRepository::with_base(cx);
    repository.write("a.txt", "changed\n");
    repository.write("unknown.txt", "unknown\n");
    let stash = repository
        .stash(NewStash {
            message: "work".into(),
            include_untracked: true,
            ..NewStash::default()
        })
        .await;
    assert_eq!(repository.run(&["status", "--porcelain"]), "");
    assert_eq!(repository.stash_messages(), ["On main: work"]);
    let files = repository
        .git
        .stashed_files(&stash, &repository.environment)
        .await
        .unwrap();
    assert_eq!(
        files,
        [
            StashedFile {
                status: 'M',
                path: repo_path("a.txt")
            },
            StashedFile {
                status: '?',
                path: repo_path("unknown.txt")
            }
        ]
    );

    let take = |removes_it| {
        repository
            .git
            .take_stash(&stash, removes_it, &repository.environment)
    };
    assert_eq!(take(false).await.unwrap(), UnstashOutcome::Restored);
    assert_eq!(repository.stash_messages().len(), 1);
    repository.run(&["checkout", "--quiet", "--", "a.txt"]);
    repository.remove("unknown.txt");
    assert_eq!(take(true).await.unwrap(), UnstashOutcome::Restored);
    assert_eq!(repository.read("a.txt"), b"changed\n");
    assert_eq!(repository.read("unknown.txt"), b"unknown\n");
    assert_eq!(repository.stash_messages().len(), 0);
}

#[gpui::test]
async fn test_a_stash_is_known_by_its_commit_and_not_by_its_number(cx: &mut TestAppContext) {
    let repository = TestRepository::with_base(cx);
    repository.write("a.txt", "first\n");
    let first = repository.stash(named("first")).await;
    repository.write("a.txt", "second\n");
    repository.run(&["stash", "push", "--quiet", "--message", "second"]);
    repository
        .git
        .drop_stash(&first, &repository.environment)
        .await
        .unwrap();
    assert_eq!(repository.stash_messages(), ["On main: second"]);
    assert!(
        repository
            .git
            .drop_stash(&first, &repository.environment)
            .await
            .is_err()
    );
    assert_eq!(repository.stash_messages().len(), 1);
}

#[gpui::test]
async fn test_clearing_deletes_only_the_stashes_that_were_shown(cx: &mut TestAppContext) {
    let repository = TestRepository::with_base(cx);
    repository.write("a.txt", "first\n");
    let first = repository.stash(named("first")).await;
    repository.write("a.txt", "second\n");
    let second = repository.stash(named("second")).await;
    let clear = |expected: Vec<String>| {
        let repository = &repository;
        async move {
            repository
                .git
                .clear_stashes(&expected, &repository.environment)
                .await
        }
    };
    assert!(clear(vec![first.clone()]).await.is_err());
    assert_eq!(repository.stash_messages().len(), 2);
    clear(vec![second, first]).await.unwrap();
    assert_eq!(repository.stash_messages().len(), 0);
}

#[gpui::test]
async fn test_a_stash_that_conflicts_is_kept(cx: &mut TestAppContext) {
    let repository = TestRepository::with_base(cx);
    repository.write("a.txt", "stashed\n");
    let stash = repository.stash(named("work")).await;

    // Git refuses to overwrite an uncommitted change.
    repository.write("a.txt", "unsaved\n");
    let error = repository
        .git
        .take_stash(&stash, true, &repository.environment)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("a.txt"), "{error:#}");
    assert_eq!(repository.read("a.txt"), b"unsaved\n");

    repository.commit_all("other");
    let outcome = repository
        .git
        .take_stash(&stash, true, &repository.environment)
        .await
        .unwrap();
    assert_eq!(outcome, UnstashOutcome::Conflicts(vec!["a.txt".into()]));
    assert_eq!(repository.stash_messages().len(), 1);
}

#[gpui::test]
async fn test_conflicts_from_before_are_not_those_of_another_stash(cx: &mut TestAppContext) {
    let repository = TestRepository::with_base(cx);
    repository.write("a.txt", "first\n");
    let first = repository.stash(named("first")).await;
    repository.write("b.txt", "second\n");
    let second = repository
        .stash(NewStash {
            include_untracked: true,
            ..named("second")
        })
        .await;
    repository.write("a.txt", "other\n");
    repository.commit_all("other");
    let take = |stash: String| {
        let repository = &repository;
        async move {
            repository
                .git
                .take_stash(&stash, true, &repository.environment)
                .await
        }
    };
    assert!(matches!(
        take(first).await.unwrap(),
        UnstashOutcome::Conflicts(_)
    ));
    // Who is told that the second one conflicts, too, drops it and loses it.
    let error = take(second).await.unwrap_err();
    assert!(error.to_string().contains("a.txt"), "{error}");
    assert_eq!(repository.stash_messages().len(), 2);
}

#[gpui::test]
async fn test_a_stash_does_not_overwrite_files_that_git_does_not_track(cx: &mut TestAppContext) {
    let repository = TestRepository::with_base(cx);
    repository.write("a.txt", "changed\n");
    repository.write("unknown.txt", "stashed\n");
    repository.write("ignored.txt", "stashed\n");
    repository.run(&["add", "ignored.txt"]);
    let stash = repository
        .stash(NewStash {
            include_untracked: true,
            ..named("work")
        })
        .await;
    repository.write(".git/info/exclude", "ignored.txt\n");
    repository.write("unknown.txt", "mine\n");
    repository.write("ignored.txt", "mine\n");
    let error = repository
        .git
        .take_stash(&stash, true, &repository.environment)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unknown.txt") && error.contains("ignored.txt"),
        "{error}"
    );
    assert_eq!(repository.read("unknown.txt"), b"mine\n");
    assert_eq!(repository.read("ignored.txt"), b"mine\n");
    // Nothing is half done.
    assert_eq!(repository.read("a.txt"), b"base\n");
    assert_eq!(repository.stash_messages().len(), 1);
}

#[gpui::test]
async fn test_a_branch_from_a_stash_starts_where_the_stash_was_made(cx: &mut TestAppContext) {
    let repository = TestRepository::with_base(cx);
    let base = repository.run(&["rev-parse", "HEAD"]);
    repository.write("a.txt", "stashed\n");
    let stash = repository.stash(named("work")).await;
    repository.write("a.txt", "later\n");
    repository.commit_all("later");

    let branch = |name| {
        repository
            .git
            .branch_from_stash(&stash, name, &repository.environment)
    };
    assert!(branch("not a name").await.is_err());
    assert!(branch("--force").await.is_err());
    assert_eq!(repository.stash_messages().len(), 1);
    branch("from-stash").await.unwrap();
    assert_eq!(repository.run(&["branch", "--show-current"]), "from-stash");
    assert_eq!(repository.run(&["rev-parse", "HEAD"]), base);
    assert_eq!(repository.read("a.txt"), b"stashed\n");
    assert_eq!(repository.stash_messages().len(), 0);
}

#[gpui::test]
async fn test_stashing_keeps_the_index_when_asked_and_says_when_there_is_nothing(
    cx: &mut TestAppContext,
) {
    let repository = TestRepository::with_base(cx);
    let error = repository
        .git
        .stash_changes(&NewStash::default(), &repository.environment)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "There are no changes to stash.");

    repository.write("staged.txt", "staged\n");
    repository.run(&["add", "staged.txt"]);
    repository.write("a.txt", "changed\n");
    repository
        .stash(NewStash {
            keep_index: true,
            ..NewStash::default()
        })
        .await;
    assert_eq!(repository.read("a.txt"), b"base\n");
    assert_eq!(repository.read("staged.txt"), b"staged\n");
}
