use super::*;
use crate::repository::{GitRepository as _, RealGitRepository};
use gpui::TestAppContext;
use pretty_assertions::assert_eq;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A bare repository as the remote, the repository under test, and one of somebody else.
struct Fixture {
    directory: tempfile::TempDir,
    environment: HashMap<String, String>,
    git: FeatherGit,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let environment: HashMap<String, String> = [
            ("GIT_CONFIG_GLOBAL", ""),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_AUTHOR_NAME", "Test"),
            ("GIT_AUTHOR_EMAIL", "test@example.com"),
            ("GIT_COMMITTER_NAME", "Test"),
            ("GIT_COMMITTER_EMAIL", "test@example.com"),
            // Starts no window that asks for a password.
            ("GIT_ASKPASS", "echo"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        let origin = directory.path().join("origin.git");
        let work = directory.path().join("work tree");
        fs::create_dir_all(&origin).unwrap();
        fs::create_dir_all(&work).unwrap();
        run_git(
            &origin,
            &environment,
            &["init", "--quiet", "--bare", "-b", "main"],
        );
        run_git(&work, &environment, &["init", "--quiet", "-b", "main"]);
        let repository =
            RealGitRepository::new(&work.join(".git"), None, Some("git".into()), cx.executor())
                .unwrap();
        repository.set_trusted(true);
        let this = Self {
            git: repository.feather_git().unwrap(),
            environment,
            directory,
        };
        this.run(&["config", "core.autocrlf", "false"]);
        this.run(&["remote", "add", "origin", &origin.to_string_lossy()]);
        this.write("a.txt", "one\n");
        this.commit_all("base");
        this.run(&["push", "--quiet", "--set-upstream", "origin", "main"]);
        this.run_in(
            this.directory.path(),
            &["clone", "--quiet", &origin.to_string_lossy(), "other"],
        );
        this.run_in(&this.other(), &["config", "core.autocrlf", "false"]);
        this
    }

    fn work(&self) -> PathBuf {
        self.directory.path().join("work tree")
    }

    fn other(&self) -> PathBuf {
        self.directory.path().join("other")
    }

    fn origin(&self) -> PathBuf {
        self.directory.path().join("origin.git")
    }

    #[track_caller]
    fn run_in(&self, directory: &Path, arguments: &[&str]) -> String {
        run_git(directory, &self.environment, arguments)
    }

    #[track_caller]
    fn run(&self, arguments: &[&str]) -> String {
        self.run_in(&self.work(), arguments)
    }

    #[track_caller]
    fn write(&self, path: &str, content: &str) {
        fs::write(self.work().join(path), content).unwrap();
    }

    #[track_caller]
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.work().join(path)).unwrap()
    }

    #[track_caller]
    fn commit_all(&self, message: &str) {
        self.run(&["add", "--all"]);
        self.run(&["commit", "--quiet", "-m", message]);
    }

    /// Somebody else changes a file of a branch and pushes it.
    #[track_caller]
    fn push_from_other(&self, branch: &str, path: &str, content: &str, message: &str) {
        let other = self.other();
        self.run_in(&other, &["fetch", "--quiet", "origin"]);
        self.run_in(&other, &["checkout", "--quiet", branch]);
        self.run_in(
            &other,
            &["reset", "--quiet", "--hard", &format!("origin/{branch}")],
        );
        fs::write(other.join(path), content).unwrap();
        self.run_in(&other, &["add", "--all"]);
        self.run_in(&other, &["commit", "--quiet", "-m", message]);
        self.run_in(&other, &["push", "--quiet", "origin", branch]);
    }

    fn askpass(cx: &mut TestAppContext) -> AskPassDelegate {
        AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {})
    }

    async fn plan(&self, branch: Option<&str>) -> PushPlan {
        self.git
            .push_plan(branch, None, &self.environment)
            .await
            .unwrap()
    }

    async fn push(&self, request: PushRequest, cx: &mut TestAppContext) -> Result<PushOutcome> {
        self.git
            .push(request, Self::askpass(cx), &self.environment)
            .await
    }

    async fn update(&self, method: UpdateMethod, cx: &mut TestAppContext) -> Result<UpdateOutcome> {
        self.git
            .update(method, Self::askpass(cx), &self.environment)
            .await
    }
}

#[track_caller]
#[allow(clippy::disallowed_methods)]
fn run_git(directory: &Path, environment: &HashMap<String, String>, arguments: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .envs(environment)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string()
}

fn subjects(commits: &[ListedCommit]) -> Vec<&str> {
    commits
        .iter()
        .map(|commit| commit.subject.as_str())
        .collect()
}

fn request(plan: &PushPlan) -> PushRequest {
    PushRequest {
        remote: plan.target.remote.clone(),
        source: format!("refs/heads/{}", plan.branch),
        destination: format!("refs/heads/{}", plan.target.branch),
        set_upstream: !plan.has_upstream,
        force_from: None,
        tags: None,
        protected_branches: vec!["main".into(), "master".into()],
    }
}

#[gpui::test]
async fn a_push_plan_lists_the_commits_and_what_a_force_would_overwrite(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.write("b ü.txt", "two\n");
    fixture.commit_all("second");

    let plan = fixture.plan(None).await;
    assert_eq!(
        (plan.target.remote.as_str(), plan.target.branch.as_str()),
        ("origin", "main")
    );
    assert!(plan.has_upstream && !plan.is_new_branch);
    assert_eq!(subjects(&plan.commits), ["second"]);
    assert_eq!(
        plan.commits[0].files,
        [ListedFile {
            status: 'A',
            path: "b ü.txt".into()
        }]
    );
    assert_eq!(plan.overwritten, []);
    assert_eq!(
        plan.remote_commit,
        Some(fixture.run(&["rev-parse", "origin/main"]))
    );
    let difference = fixture
        .git
        .commit_difference(&plan.commits[0].sha, "b ü.txt", &fixture.environment)
        .await
        .unwrap();
    assert!(difference.contains("+two"), "{difference}");

    // A branch that the remote does not have gets everything that no branch of the remote has.
    fixture.run(&["checkout", "--quiet", "-b", "topic"]);
    fixture.write("c.txt", "three\n");
    fixture.commit_all("third");
    let plan = fixture.plan(Some("topic")).await;
    assert!(!plan.has_upstream && plan.is_new_branch);
    assert_eq!(plan.target.branch, "topic");
    assert_eq!(subjects(&plan.commits), ["third", "second"]);

    fixture.push_from_other("main", "d.txt", "theirs\n", "theirs");
    fixture.run(&["fetch", "--quiet", "origin"]);
    let plan = fixture.plan(Some("main")).await;
    assert_eq!(subjects(&plan.overwritten), ["theirs"]);

    let invalid = PushTarget {
        remote: "origin".into(),
        branch: "a..b".into(),
    };
    let error = fixture
        .git
        .push_plan(None, Some(invalid), &fixture.environment)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not a valid name"), "{error}");
}

#[gpui::test]
async fn a_forced_push_overwrites_only_what_was_shown(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.run(&["checkout", "--quiet", "-b", "topic"]);
    fixture.write("b.txt", "mine\n");
    fixture.commit_all("mine");
    let plan = fixture.plan(None).await;
    assert_eq!(
        fixture.push(request(&plan), cx).await.unwrap(),
        PushOutcome::Pushed
    );
    assert_eq!(fixture.run(&["config", "branch.topic.remote"]), "origin");
    let plan = fixture.plan(None).await;
    assert_eq!(
        fixture.push(request(&plan), cx).await.unwrap(),
        PushOutcome::UpToDate
    );

    fixture.push_from_other("topic", "c.txt", "theirs\n", "theirs");
    fixture.run(&["commit", "--quiet", "--amend", "-m", "mine, changed"]);
    let plan = fixture.plan(None).await;
    let outcome = fixture.push(request(&plan), cx).await.unwrap();
    assert!(
        matches!(
            outcome,
            PushOutcome::Rejected {
                is_stale: false,
                ..
            }
        ),
        "{outcome:?}"
    );

    // What is on the remote now was not shown, so the lease refuses.
    fixture.run(&["fetch", "--quiet", "origin"]);
    let shown = fixture.plan(None).await;
    assert_eq!(subjects(&shown.overwritten), ["theirs", "mine"]);
    fixture.push_from_other("topic", "c.txt", "newer\n", "newer");
    let newest = fixture.run_in(&fixture.origin(), &["rev-parse", "topic"]);
    fixture.run(&["fetch", "--quiet", "origin"]);
    let forced = PushRequest {
        force_from: shown.remote_commit.clone(),
        ..request(&shown)
    };
    let outcome = fixture.push(forced, cx).await.unwrap();
    assert!(
        matches!(outcome, PushOutcome::Rejected { is_stale: true, .. }),
        "{outcome:?}"
    );
    assert_eq!(
        fixture.run_in(&fixture.origin(), &["rev-parse", "topic"]),
        newest
    );

    let shown = fixture.plan(None).await;
    let forced = PushRequest {
        force_from: shown.remote_commit.clone(),
        ..request(&shown)
    };
    assert_eq!(fixture.push(forced, cx).await.unwrap(), PushOutcome::Pushed);
    assert_eq!(
        fixture.run_in(&fixture.origin(), &["rev-parse", "topic"]),
        fixture.run(&["rev-parse", "topic"])
    );
}

#[test]
fn protected_branches_are_named_or_matched_by_a_pattern() {
    let patterns: Vec<String> = ["main", "release/*", "*-stable", "v*.x*"]
        .map(String::from)
        .to_vec();
    for name in [
        "main",
        "release/1.0",
        "release/a/b",
        "1.2-stable",
        "v1.x",
        "v2.x-old",
    ] {
        assert!(is_protected_branch(name, &patterns), "{name}");
    }
    for name in ["mains", "release", "releases/1", "stable-1", "v1", "topic"] {
        assert!(!is_protected_branch(name, &patterns), "{name}");
    }
    assert!(!is_protected_branch("main", &[]));
}

#[gpui::test]
async fn a_protected_branch_is_never_force_pushed(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let pushed = fixture.run(&["rev-parse", "origin/main"]);
    fixture.run(&["commit", "--quiet", "--amend", "-m", "rewritten"]);
    let forced = PushRequest {
        remote: "origin".into(),
        source: "refs/heads/main".into(),
        destination: "refs/heads/main".into(),
        set_upstream: false,
        force_from: Some(pushed.clone()),
        tags: None,
        protected_branches: vec!["ma*".into()],
    };
    let error = fixture.push(forced, cx).await.unwrap_err();
    assert!(error.to_string().contains("protected"), "{error}");
    assert_eq!(
        fixture.run_in(&fixture.origin(), &["rev-parse", "main"]),
        pushed
    );

    fixture.run(&["reset", "--quiet", "--hard", "origin/main"]);
    fixture.run(&["tag", "v1"]);
    let with_tags = PushRequest {
        remote: "origin".into(),
        source: "refs/heads/main".into(),
        destination: "refs/heads/main".into(),
        set_upstream: false,
        force_from: None,
        tags: Some(PushTags::All),
        protected_branches: Vec::new(),
    };
    fixture.push(with_tags, cx).await.unwrap();
    assert_eq!(fixture.run_in(&fixture.origin(), &["tag"]), "v1");
}

#[gpui::test]
async fn an_update_keeps_uncommitted_changes(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let outcome = fixture.update(UpdateMethod::Merge, cx).await.unwrap();
    assert_eq!(
        outcome,
        UpdateOutcome::UpToDate {
            upstream: "origin/main".into()
        }
    );

    fixture.push_from_other("main", "c.txt", "theirs\n", "theirs");
    fixture.write("a.txt", "one\nedited\n");
    fixture.write("staged.txt", "staged\n");
    fixture.run(&["add", "staged.txt"]);
    let outcome = fixture.update(UpdateMethod::Merge, cx).await.unwrap();
    let UpdateOutcome::Updated {
        commits, changes, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(subjects(&commits), ["theirs"]);
    assert_eq!(changes, RestoredChanges::Restored);
    assert_eq!(fixture.read("a.txt"), "one\nedited\n");
    assert_eq!(fixture.read("c.txt"), "theirs\n");
    assert_eq!(
        fixture.run(&["status", "--porcelain"]),
        " M a.txt\nA  staged.txt"
    );
    assert_eq!(fixture.run(&["stash", "list"]), "");

    fixture.run(&["commit", "--quiet", "--all", "-m", "local"]);
    fixture.push_from_other("main", "d.txt", "more\n", "more");
    let outcome = fixture.update(UpdateMethod::Rebase, cx).await.unwrap();
    assert!(
        matches!(outcome, UpdateOutcome::Updated { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        fixture.run(&["log", "--format=%s"]),
        "local\nmore\ntheirs\nbase"
    );
}

#[gpui::test]
async fn an_update_with_conflicts_leaves_the_changes_recoverable(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.write("b.txt", "kept\n");
    fixture.commit_all("add b");
    fixture.run(&["push", "--quiet", "origin", "main"]);
    fixture.push_from_other("main", "a.txt", "theirs\n", "theirs");
    fixture.write("a.txt", "mine\n");
    fixture.commit_all("mine");
    fixture.write("b.txt", "uncommitted\n");

    let outcome = fixture.update(UpdateMethod::Merge, cx).await.unwrap();
    let UpdateOutcome::Stopped {
        saved: Some(saved), ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(fixture.read("b.txt"), "kept\n");
    assert!(fixture.run(&["stash", "list"]).contains(&saved.message));

    fixture.run(&["merge", "--abort"]);
    // Another stash on top does not confuse it.
    fixture.write("a.txt", "something else\n");
    fixture.run(&["stash", "push", "--quiet"]);
    let restored = fixture
        .git
        .restore_saved_changes(&saved, &fixture.environment)
        .await
        .unwrap();
    assert_eq!(restored, RestoredChanges::Restored);
    assert_eq!(fixture.read("b.txt"), "uncommitted\n");
    assert_eq!(fixture.read("a.txt"), "mine\n");
}

#[gpui::test]
async fn changes_that_conflict_with_the_update_stay_in_the_stash(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.push_from_other("main", "a.txt", "theirs\n", "theirs");
    fixture.write("a.txt", "uncommitted\n");

    let outcome = fixture.update(UpdateMethod::Merge, cx).await.unwrap();
    let UpdateOutcome::Updated { changes, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let RestoredChanges::Conflicts(saved) = changes else {
        panic!("{changes:?}");
    };
    let content = fixture.read("a.txt");
    assert!(content.contains("uncommitted") && content.contains("theirs"));
    assert!(fixture.run(&["stash", "list"]).contains(&saved.message));
}

#[gpui::test]
async fn an_update_that_cannot_start_changes_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.push_from_other("main", "new.txt", "theirs\n", "theirs");
    fixture.write("new.txt", "untracked\n");
    fixture.write("a.txt", "edited\n");
    let head = fixture.run(&["rev-parse", "HEAD"]);

    let error = fixture.update(UpdateMethod::Merge, cx).await.unwrap_err();
    assert!(error.to_string().contains("new.txt"), "{error}");
    assert_eq!(fixture.run(&["rev-parse", "HEAD"]), head);
    assert_eq!(fixture.read("new.txt"), "untracked\n");
    assert_eq!(fixture.read("a.txt"), "edited\n");
    assert_eq!(fixture.run(&["stash", "list"]), "");

    fixture.run(&["checkout", "--quiet", "--detach"]);
    let outcome = fixture.update(UpdateMethod::Merge, cx).await.unwrap();
    assert!(
        matches!(outcome, UpdateOutcome::Skipped { .. }),
        "{outcome:?}"
    );
}

#[gpui::test]
async fn two_branches_are_compared_both_ways(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.run(&["branch", "topic"]);
    fixture.write("b.txt", "main\n");
    fixture.commit_all("on main");
    fixture.run(&["checkout", "--quiet", "topic"]);
    fixture.write("c.txt", "topic\n");
    fixture.commit_all("on topic");

    let theirs = fixture
        .git
        .commits_between("refs/heads/main", "refs/heads/topic", &fixture.environment)
        .await
        .unwrap();
    assert_eq!(subjects(&theirs), ["on topic"]);
    let ours = fixture
        .git
        .commits_between("refs/heads/topic", "refs/heads/main", &fixture.environment)
        .await
        .unwrap();
    assert_eq!(subjects(&ours), ["on main"]);
}

#[gpui::test]
async fn an_update_does_not_overwrite_an_ignored_file(cx: &mut TestAppContext) {
    for method in [UpdateMethod::Merge, UpdateMethod::Rebase] {
        let fixture = Fixture::new(cx);
        fixture.push_from_other("main", "local.env", "theirs\n", "theirs");
        fixture.write(".git/info/exclude", "*.env\n");
        fixture.write("local.env", "my secret\n");
        fixture.write("a.txt", "edited\n");
        let head = fixture.run(&["rev-parse", "HEAD"]);

        let error = fixture.update(method, cx).await.unwrap_err();
        assert!(error.to_string().contains("local.env"), "{error}");
        assert_eq!(fixture.read("local.env"), "my secret\n");
        assert_eq!(fixture.read("a.txt"), "edited\n");
        assert_eq!(fixture.run(&["rev-parse", "HEAD"]), head);
        assert_eq!(fixture.run(&["stash", "list"]), "");
    }
}

#[gpui::test]
async fn an_update_in_steps_notices_a_branch_that_moved(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.push_from_other("main", "c.txt", "theirs\n", "theirs");
    let prepare = |cx: &mut TestAppContext| {
        let askpass = Fixture::askpass(cx);
        fixture
            .git
            .prepare_update(UpdateMethod::Merge, askpass, &fixture.environment)
    };
    let PreparedUpdate::Incoming(incoming) = prepare(cx).await.unwrap() else {
        panic!("there is a commit to bring");
    };
    assert_eq!(subjects(&incoming.commits), ["theirs"]);
    fixture.write("d.txt", "local\n");
    fixture.commit_all("local");
    let head = fixture.run(&["rev-parse", "HEAD"]);
    fixture
        .git
        .integrate(UpdateMethod::Merge, &incoming, &fixture.environment)
        .await
        .unwrap_err();
    assert_eq!(fixture.run(&["rev-parse", "HEAD"]), head);

    let PreparedUpdate::Incoming(incoming) = prepare(cx).await.unwrap() else {
        panic!("there is still a commit to bring");
    };
    let outcome = fixture
        .git
        .integrate(UpdateMethod::Merge, &incoming, &fixture.environment)
        .await
        .unwrap();
    assert!(matches!(outcome, UpdateOutcome::Updated { .. }));
    assert_eq!(fixture.read("c.txt"), "theirs\n");
}

/// Lines from 1 to 20 with some of them replaced.
fn twenty_lines(replaced: &[(usize, &str)]) -> String {
    (1..=20)
        .map(|number| {
            let text = replaced
                .iter()
                .find(|(line, _)| *line == number)
                .map_or_else(|| number.to_string(), |(_, text)| text.to_string());
            format!("{text}\n")
        })
        .collect()
}

#[gpui::test]
async fn a_file_that_was_taken_out_of_git_is_not_overwritten(cx: &mut TestAppContext) {
    for method in [UpdateMethod::Merge, UpdateMethod::Rebase] {
        let fixture = Fixture::new(cx);
        fixture.run(&["rm", "--quiet", "--cached", "a.txt"]);
        fixture.write(".gitignore", "a.txt\n");
        fixture.commit_all("keep a.txt out of Git");
        fixture.write("a.txt", "my secret\n");
        fixture.push_from_other("main", "a.txt", "theirs\n", "theirs");
        let head = fixture.run(&["rev-parse", "HEAD"]);

        let error = fixture.update(method, cx).await.unwrap_err();
        assert!(error.to_string().contains("a.txt"), "{error}");
        assert_eq!(fixture.read("a.txt"), "my secret\n");
        assert_eq!(fixture.run(&["rev-parse", "HEAD"]), head);
    }

    // A merge has nothing to write when only this side has changed the file.
    let fixture = Fixture::new(cx);
    fixture.run(&["rm", "--quiet", "--cached", "a.txt"]);
    fixture.write(".gitignore", "a.txt\n");
    fixture.commit_all("keep a.txt out of Git");
    fixture.write("a.txt", "my secret\n");
    fixture.push_from_other("main", "c.txt", "theirs\n", "theirs");
    let outcome = fixture.update(UpdateMethod::Merge, cx).await.unwrap();
    assert!(
        matches!(outcome, UpdateOutcome::Updated { .. }),
        "{outcome:?}"
    );
    assert_eq!(fixture.read("a.txt"), "my secret\n");
}

#[gpui::test]
async fn a_rebase_does_not_stop_halfway_at_an_ignored_file(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.write("local.env", "committed by mistake\n");
    fixture.commit_all("add local.env");
    fixture.run(&["rm", "--quiet", "--cached", "local.env"]);
    fixture.write(".gitignore", "*.env\n");
    fixture.commit_all("take it out");
    fixture.push_from_other("main", "c.txt", "theirs\n", "theirs");

    let error = fixture.update(UpdateMethod::Rebase, cx).await.unwrap_err();
    assert!(error.to_string().contains("local.env"), "{error}");
    assert_eq!(fixture.git.unfinished_operation(), None);
    assert_eq!(fixture.read("local.env"), "committed by mistake\n");
}

#[gpui::test]
async fn what_was_staged_in_part_stays_in_the_stash(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.write("n.txt", &twenty_lines(&[]));
    fixture.commit_all("numbers");
    fixture.run(&["push", "--quiet", "origin", "main"]);
    fixture.push_from_other("main", "n.txt", &twenty_lines(&[(4, "theirs")]), "theirs");
    fixture.write("n.txt", &twenty_lines(&[(1, "staged")]));
    fixture.run(&["add", "n.txt"]);
    let edited = [(1, "staged"), (20, "edited")];
    fixture.write("n.txt", &twenty_lines(&edited));

    let outcome = fixture.update(UpdateMethod::Merge, cx).await.unwrap();
    let UpdateOutcome::Updated { changes, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let RestoredChanges::NotStaged { saved, files } = changes else {
        panic!("{changes:?}");
    };
    assert_eq!(files, ["n.txt"]);
    assert_eq!(
        fixture.read("n.txt"),
        twenty_lines(&[(1, "staged"), (4, "theirs"), (20, "edited")])
    );
    assert_eq!(
        fixture.run(&["show", &format!("{}^2:n.txt", saved.sha)]),
        twenty_lines(&[(1, "staged")]).trim_end()
    );
    assert!(fixture.run(&["stash", "list"]).contains(&saved.message));
}

#[gpui::test]
async fn a_tag_with_the_name_of_the_remote_branch_is_not_merged(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.run(&["tag", "origin/main"]);
    fixture.push_from_other("main", "c.txt", "theirs\n", "theirs");
    let outcome = fixture.update(UpdateMethod::Merge, cx).await.unwrap();
    assert!(
        matches!(outcome, UpdateOutcome::Updated { .. }),
        "{outcome:?}"
    );
    assert_eq!(fixture.read("c.txt"), "theirs\n");
}

#[gpui::test]
async fn only_the_commits_that_were_looked_at_are_brought(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.push_from_other("main", "c.txt", "theirs\n", "theirs");
    let askpass = Fixture::askpass(cx);
    let prepared = fixture
        .git
        .prepare_update(UpdateMethod::Merge, askpass, &fixture.environment)
        .await
        .unwrap();
    let PreparedUpdate::Incoming(incoming) = prepared else {
        panic!("{prepared:?}");
    };
    // Something else fetches a file that is in the way here.
    fixture.write(".git/info/exclude", "*.env\n");
    fixture.write("local.env", "my secret\n");
    fixture.push_from_other("main", "local.env", "theirs\n", "more");
    fixture.run(&["fetch", "--quiet"]);
    let error = fixture
        .git
        .integrate(UpdateMethod::Merge, &incoming, &fixture.environment)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("other commits"), "{error}");
    assert_eq!(fixture.read("local.env"), "my secret\n");
}

/// A program that holds a file open keeps Git from replacing it.
#[cfg(windows)]
#[gpui::test]
async fn the_stash_of_an_update_that_failed_halfway_is_named(cx: &mut TestAppContext) {
    use std::os::windows::fs::OpenOptionsExt as _;

    let fixture = Fixture::new(cx);
    fixture.write("b.txt", "base\n");
    fixture.commit_all("b");
    fixture.run(&["push", "--quiet", "origin", "main"]);
    fixture.push_from_other("main", "c.txt", "theirs\n", "theirs");
    fixture.write("a.txt", "mine\n");
    fixture.write("b.txt", "mine\n");
    const FILE_SHARE_READ: u32 = 1;
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(fixture.work().join("b.txt"))
        .unwrap();
    let error = fixture.update(UpdateMethod::Merge, cx).await.unwrap_err();
    drop(held);

    let title = "Uncommitted changes before Update Project (main)";
    assert!(fixture.run(&["stash", "list"]).contains(title));
    assert_eq!(fixture.run(&["show", "stash@{0}:a.txt"]), "mine");
    let error = error.downcast_ref::<ChangesAreAside>().unwrap();
    assert!(error.to_string().contains(title), "{error}");
}

#[gpui::test]
async fn the_changes_of_an_interrupted_update_are_found(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let find = async |sha: Option<&str>| {
        fixture
            .git
            .stash_of_update(sha, &fixture.environment)
            .await
            .unwrap()
    };
    assert_eq!(find(None).await, None);
    let message = "Uncommitted changes before Update Project (main)";
    fixture.write("a.txt", "first\n");
    fixture.run(&["stash", "push", "--quiet", "--message", message]);
    let sha = fixture.run(&["rev-parse", "stash@{0}"]);
    fixture.write("a.txt", "other\n");
    fixture.run(&["stash", "push", "--quiet", "--message", "something else"]);
    let expected = Some(SavedChanges {
        sha: sha.clone(),
        message: message.to_string(),
    });
    assert_eq!(find(None).await, expected);
    assert_eq!(find(Some(&sha)).await, expected);
    assert_eq!(find(Some("0000")).await, None);
}
