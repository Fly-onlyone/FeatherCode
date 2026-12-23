use super::*;
use crate::repository::{GitRepository as _, RealGitRepository, repo_path};
use gpui::TestAppContext;
use pretty_assertions::assert_eq;
use std::fs;

mod history;
mod stashes;

struct TestRepository {
    directory: tempfile::TempDir,
    git: FeatherGit,
    environment: HashMap<String, String>,
}

impl TestRepository {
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
        run_git(
            directory.path(),
            &environment,
            &["init", "--quiet", "-b", "main"],
        );
        let repository = RealGitRepository::new(
            &directory.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();
        repository.set_trusted(true);
        let this = Self {
            git: repository.feather_git().unwrap(),
            directory,
            environment,
        };
        this.run(&["config", "core.autocrlf", "false"]);
        this.run(&["config", "core.fileMode", "false"]);
        this
    }

    #[track_caller]
    fn run(&self, arguments: &[&str]) -> String {
        run_git(self.directory.path(), &self.environment, arguments)
    }

    #[track_caller]
    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.directory.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[track_caller]
    fn read(&self, path: &str) -> Vec<u8> {
        fs::read(self.directory.path().join(path)).unwrap()
    }

    #[track_caller]
    fn remove(&self, path: &str) {
        fs::remove_file(self.directory.path().join(path)).unwrap();
    }

    fn commit_all(&self, message: &str) {
        self.run(&["add", "--all"]);
        self.run(&["commit", "--quiet", "-m", message]);
    }

    fn write_hook(&self, name: &str, script: &str) {
        let hooks = self.directory.path().join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        let path = hooks.join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    async fn head_blob(&self, path: &str) -> Vec<u8> {
        let git = self.git.git(&self.environment, None);
        run(&git, &["cat-file", "blob", &format!("HEAD:{path}")], None)
            .await
            .unwrap()
    }

    /// The part of the state that a commit that fails must not change.
    fn state(&self) -> (String, String, String, Vec<String>) {
        let mut git_files: Vec<String> = fs::read_dir(self.directory.path().join(".git"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "COMMIT_EDITMSG")
            .collect();
        git_files.sort();
        (
            self.run(&["log", "--format=%H"]),
            self.run(&["ls-files", "--stage"]),
            self.run(&["status", "--porcelain"]),
            git_files,
        )
    }

    async fn commit(
        &self,
        message: &str,
        files: Vec<ChosenFile>,
        options: CommitOptions,
        cx: &mut TestAppContext,
    ) -> Result<CommitOutcome> {
        self.git
            .commit(
                ChosenCommit {
                    message: message.to_string(),
                    author: None,
                    options,
                    files,
                },
                AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
                &self.environment,
            )
            .await
    }

    async fn hunks(&self, path: &str) -> Option<FileHunks> {
        self.git
            .hunks(&repo_path(path), &self.environment)
            .await
            .unwrap()
    }
}

#[allow(clippy::disallowed_methods)]
#[track_caller]
fn run_git(directory: &Path, environment: &HashMap<String, String>, arguments: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "core.quotePath=false"])
        .args(arguments)
        .current_dir(directory)
        .envs(environment)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string()
}

fn whole(path: &str) -> ChosenFile {
    ChosenFile {
        path: repo_path(path),
        content: None,
    }
}

fn numbered_lines(count: usize) -> String {
    (1..=count)
        .map(|number| format!("line {number}\n"))
        .collect()
}

#[gpui::test]
async fn a_commit_holds_exactly_what_is_chosen(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("modified.txt", "one\n");
    repository.write("hunks.txt", numbered_lines(20));
    repository.write("deleted.txt", "gone\n");
    repository.write("old name.txt", "moved\nfile\n");
    repository.write("windows.txt", "a\r\nb\r\nc\r\n");
    repository.write("latin.txt", b"caf\xe9\n");
    repository.write("image.bin", b"\0\x01\x02");
    repository.write("staged.txt", "base\n");
    repository.write("both.txt", "base\n");
    repository.write("left.txt", "base\n");
    repository.commit_all("base");

    repository.write("modified.txt", "one\ntwo\n");
    repository.write(
        "hunks.txt",
        numbered_lines(20)
            .replace("line 2\n", "chosen 2\n")
            .replace("line 10\n", "left 10\n")
            .replace("line 19\n", "chosen 19\nadded\n"),
    );
    repository.remove("deleted.txt");
    fs::rename(
        repository.directory.path().join("old name.txt"),
        repository.directory.path().join("new näme.txt"),
    )
    .unwrap();
    repository.write("windows.txt", "a\r\nB\r\nc\r\n");
    repository.write("latin.txt", b"caf\xe9 cr\xe8me\n");
    repository.write("image.bin", b"\0\x01\x03\r\n");
    repository.write("folder/new.txt", "new\n");
    repository.write("untracked.txt", "not chosen\n");
    repository.write("staged.txt", "staged\n");
    repository.run(&["add", "staged.txt"]);
    repository.write("both.txt", "staged\n");
    repository.run(&["add", "both.txt"]);
    repository.write("both.txt", "staged\nand more\n");
    repository.write("left.txt", "not chosen\n");
    // What was staged of a chosen file is not what is committed.
    repository.run(&["add", "hunks.txt"]);

    let hunks = repository.hunks("hunks.txt").await.unwrap();
    assert_eq!(hunks.hunks.len(), 3);
    assert_eq!(hunks.hunks[2].old, 18..19);
    assert_eq!(hunks.hunks[2].new, 18..20);
    let mut files: Vec<ChosenFile> = [
        "modified.txt",
        "deleted.txt",
        "old name.txt",
        "new näme.txt",
        "windows.txt",
        "latin.txt",
        "image.bin",
        "folder/new.txt",
    ]
    .into_iter()
    .map(whole)
    .collect();
    files.push(ChosenFile {
        path: repo_path("hunks.txt"),
        content: Some(hunks.compose(|index| index != 1)),
    });
    let outcome = repository
        .commit("Chosen\n\nWith a body", files, CommitOptions::default(), cx)
        .await
        .unwrap();

    assert_eq!(outcome.index_problem, None);
    assert_eq!(outcome.sha, repository.run(&["rev-parse", "HEAD"]));
    assert_eq!(
        repository.run(&["log", "-1", "--format=%B"]),
        "Chosen\n\nWith a body"
    );
    assert_eq!(
        repository.run(&["show", "--format=", "--name-status", "-M", "HEAD"]),
        "D\tdeleted.txt\n\
         A\tfolder/new.txt\n\
         M\thunks.txt\n\
         M\timage.bin\n\
         M\tlatin.txt\n\
         M\tmodified.txt\n\
         R100\told name.txt\tnew näme.txt\n\
         M\twindows.txt"
    );
    assert_eq!(
        repository.head_blob("hunks.txt").await,
        numbered_lines(20)
            .replace("line 2\n", "chosen 2\n")
            .replace("line 19\n", "chosen 19\nadded\n")
            .into_bytes()
    );
    assert_eq!(
        repository.head_blob("windows.txt").await,
        b"a\r\nB\r\nc\r\n"
    );
    assert_eq!(
        repository.head_blob("latin.txt").await,
        b"caf\xe9 cr\xe8me\n"
    );
    assert_eq!(repository.head_blob("image.bin").await, b"\0\x01\x03\r\n");

    let mut status: Vec<String> = repository
        .run(&["status", "--porcelain"])
        .lines()
        .map(str::to_string)
        .collect();
    status.sort();
    assert_eq!(
        status,
        [
            " M hunks.txt",
            " M left.txt",
            "?? untracked.txt",
            "M  staged.txt",
            "MM both.txt",
        ]
    );
    let rest = repository.hunks("hunks.txt").await.unwrap();
    assert_eq!(rest.hunks.len(), 1);
    assert_eq!(rest.hunks[0].new_text, b"left 10\n");
    assert_eq!(rest.old_text(&rest.hunks[0]), b"line 10\n");
}

#[gpui::test]
async fn a_mode_that_only_the_index_knows_is_committed(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("script.sh", "echo\n");
    repository.write("other.sh", "echo\n");
    repository.commit_all("base");
    repository.run(&["update-index", "--chmod=+x", "script.sh", "other.sh"]);
    repository.write("new.sh", "echo\n");
    repository.run(&["add", "--chmod=+x", "new.sh"]);

    repository
        .commit(
            "Modes",
            vec![whole("script.sh"), whole("new.sh")],
            CommitOptions::default(),
            cx,
        )
        .await
        .unwrap();

    let modes = repository.run(&["ls-tree", "HEAD", "--format=%(objectmode) %(path)"]);
    assert_eq!(modes, "100755 new.sh\n100644 other.sh\n100755 script.sh");
    assert_eq!(repository.run(&["status", "--porcelain"]), "M  other.sh");
}

#[gpui::test]
async fn a_new_commit_of_a_submodule_is_committed(cx: &mut TestAppContext) {
    let source = TestRepository::new(cx);
    source.write("file.txt", "one\n");
    source.commit_all("one");

    let repository = TestRepository::new(cx);
    let source_path = source.directory.path().to_string_lossy().replace('\\', "/");
    repository.run(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        &source_path,
        "module",
    ]);
    repository.commit_all("base");

    let module = repository.directory.path().join("module");
    fs::write(module.join("file.txt"), "two\n").unwrap();
    run_git(
        &module,
        &repository.environment,
        &["commit", "--quiet", "-am", "two"],
    );
    let module_head = run_git(&module, &repository.environment, &["rev-parse", "HEAD"]);
    assert_eq!(repository.hunks("module").await, None);

    repository
        .commit(
            "Module",
            vec![whole("module")],
            CommitOptions::default(),
            cx,
        )
        .await
        .unwrap();

    assert_eq!(repository.run(&["rev-parse", "HEAD:module"]), module_head);
    assert_eq!(repository.run(&["status", "--porcelain"]), "");
}

#[gpui::test]
async fn the_first_commit_leaves_other_staged_files_alone(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("chosen.txt", "chosen\n");
    repository.write("staged.txt", "staged\n");
    repository.run(&["add", "staged.txt"]);
    assert_eq!(repository.hunks("chosen.txt").await, None);

    repository
        .commit(
            "First",
            vec![whole("chosen.txt")],
            CommitOptions::default(),
            cx,
        )
        .await
        .unwrap();

    assert_eq!(
        repository.run(&["ls-tree", "--name-only", "HEAD"]),
        "chosen.txt"
    );
    assert_eq!(repository.run(&["status", "--porcelain"]), "A  staged.txt");
    assert_eq!(
        repository
            .git
            .files_of_last_commit(&repository.environment)
            .await
            .unwrap(),
        [('A', repo_path("chosen.txt"))]
    );
}

#[gpui::test]
async fn a_commit_that_fails_changes_nothing(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("chosen.txt", "one\n");
    repository.write("staged.txt", "one\n");
    repository.commit_all("base");
    repository.write("chosen.txt", "two\n");
    repository.write("staged.txt", "two\n");
    repository.run(&["add", "staged.txt"]);
    repository.write_hook("pre-commit", "echo the check found a problem\nexit 1");
    let state = repository.state();

    let error = repository
        .commit(
            "Message",
            vec![whole("chosen.txt")],
            CommitOptions::default(),
            cx,
        )
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("the check found a problem"),
        "{error:#}"
    );
    assert_eq!(repository.state(), state);

    for message in ["", "  \n", "# only a comment"] {
        repository
            .commit(
                message,
                vec![whole("chosen.txt")],
                CommitOptions {
                    no_verify: true,
                    ..CommitOptions::default()
                },
                cx,
            )
            .await
            .unwrap_err();
        assert_eq!(repository.state(), state);
    }

    let error = repository
        .commit("Nothing", Vec::new(), CommitOptions::default(), cx)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no changes"), "{error:#}");
    assert_eq!(repository.state(), state);
}

#[gpui::test]
async fn hooks_see_the_chosen_files_and_their_output_is_kept(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("chosen.txt", "one\n");
    repository.write("staged.txt", "one\n");
    repository.commit_all("base");
    repository.write("chosen.txt", "two\n");
    repository.write("staged.txt", "two\n");
    repository.run(&["add", "staged.txt"]);
    // A formatter in a hook changes the file and stages it, and the commit holds the result.
    repository.write_hook(
        "pre-commit",
        "echo \"checked $(git diff --cached --name-only)\"\n\
         echo formatted > chosen.txt\n\
         git add chosen.txt",
    );

    let outcome = repository
        .commit(
            "Message",
            vec![whole("chosen.txt")],
            CommitOptions::default(),
            cx,
        )
        .await
        .unwrap();

    assert!(
        outcome.output.contains("checked chosen.txt"),
        "{}",
        outcome.output
    );
    assert_eq!(repository.head_blob("chosen.txt").await, b"formatted\n");
    assert_eq!(repository.run(&["status", "--porcelain"]), "M  staged.txt");
}

#[gpui::test]
async fn amending_keeps_the_files_and_the_parent(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("base.txt", "one\n");
    repository.commit_all("base");
    let parent = repository.run(&["rev-parse", "HEAD"]);
    repository.write("first.txt", "one\n");
    repository.commit_all("first");
    repository.write("second.txt", "one\n");
    repository.write("staged.txt", "one\n");
    repository.run(&["add", "staged.txt"]);

    let options = CommitOptions {
        amend: true,
        signoff: true,
        ..CommitOptions::default()
    };
    repository
        .commit("Both", vec![whole("second.txt")], options, cx)
        .await
        .unwrap();

    assert_eq!(repository.run(&["rev-parse", "HEAD^"]), parent);
    assert_eq!(
        repository.run(&["log", "-1", "--format=%B"]),
        "Both\n\nSigned-off-by: Test <test@example.com>"
    );
    assert_eq!(
        repository
            .git
            .files_of_last_commit(&repository.environment)
            .await
            .unwrap(),
        [
            ('A', repo_path("first.txt")),
            ('A', repo_path("second.txt"))
        ]
    );
    assert_eq!(repository.run(&["status", "--porcelain"]), "A  staged.txt");

    // Only the message changes.
    repository
        .commit("Other message", Vec::new(), options, cx)
        .await
        .unwrap();
    assert_eq!(repository.run(&["rev-parse", "HEAD^"]), parent);
    assert_eq!(repository.run(&["status", "--porcelain"]), "A  staged.txt");
}

#[gpui::test]
async fn a_merge_commits_everything_once_it_is_resolved(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("conflict.txt", "base\n");
    repository.write("theirs.txt", "base\n");
    repository.write("ours.txt", "base\n");
    repository.commit_all("base");
    repository.run(&["switch", "--quiet", "-c", "other"]);
    repository.write("conflict.txt", "theirs\n");
    repository.write("theirs.txt", "theirs\n");
    repository.commit_all("theirs");
    repository.run(&["switch", "--quiet", "main"]);
    repository.write("conflict.txt", "ours\n");
    repository.commit_all("ours");
    let git = repository.git.git(&repository.environment, None);
    run(&git, &["merge", "other"], None).await.unwrap_err();
    repository.write("ours.txt", "changed while merging\n");
    repository.write("untracked.txt", "left\n");

    assert_eq!(
        repository.git.unfinished_operation(),
        Some(UnfinishedOperation::Merge)
    );
    let state = repository.state();
    let error = repository
        .commit(
            "Merge",
            vec![whole("ours.txt")],
            CommitOptions::default(),
            cx,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("conflict.txt"), "{error:#}");
    assert_eq!(repository.state(), state);

    repository.write("conflict.txt", "resolved\n");
    repository.run(&["add", "conflict.txt"]);
    repository
        .commit("Merge", Vec::new(), CommitOptions::default(), cx)
        .await
        .unwrap();

    assert_eq!(
        repository
            .run(&["log", "-1", "--format=%P"])
            .split(' ')
            .count(),
        2
    );
    assert_eq!(repository.head_blob("conflict.txt").await, b"resolved\n");
    assert_eq!(repository.head_blob("theirs.txt").await, b"theirs\n");
    assert_eq!(
        repository.head_blob("ours.txt").await,
        b"changed while merging\n"
    );
    assert_eq!(repository.git.unfinished_operation(), None);
    assert_eq!(
        repository.run(&["status", "--porcelain"]),
        "?? untracked.txt"
    );
}

#[gpui::test]
async fn a_cherry_pick_is_finished_by_the_commit(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("file.txt", "base\n");
    repository.commit_all("base");
    repository.run(&["switch", "--quiet", "-c", "other"]);
    repository.write("file.txt", "theirs\n");
    repository.commit_all("theirs");
    repository.run(&["switch", "--quiet", "main"]);
    repository.write("file.txt", "ours\n");
    repository.commit_all("ours");
    let git = repository.git.git(&repository.environment, None);
    run(&git, &["cherry-pick", "other"], None)
        .await
        .unwrap_err();
    assert_eq!(
        repository.git.unfinished_operation(),
        Some(UnfinishedOperation::CherryPick)
    );

    repository.write("file.txt", "both\n");
    repository.run(&["add", "file.txt"]);
    repository
        .commit("Picked", Vec::new(), CommitOptions::default(), cx)
        .await
        .unwrap();
    assert_eq!(repository.git.unfinished_operation(), None);
    assert_eq!(repository.head_blob("file.txt").await, b"both\n");
}

#[gpui::test]
async fn hunks_compare_what_git_stores(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("text.txt", "a\nb\nc\nd\ne\nf");
    repository.write("binary.bin", b"a\0b\n");
    repository.commit_all("base");
    repository.run(&["config", "core.autocrlf", "true"]);
    repository.write("text.txt", "A\r\nb\r\nc\r\nd\r\ne\r\nf\r\n");
    repository.write("binary.bin", b"a\0c\n");
    repository.write("new.txt", "new\n");

    let hunks = repository.hunks("text.txt").await.unwrap();
    assert_eq!(
        hunks.hunks,
        [
            ChangedLines {
                old: 0..1,
                new: 0..1,
                new_text: b"A\n".to_vec()
            },
            ChangedLines {
                old: 5..6,
                new: 5..6,
                new_text: b"f\n".to_vec()
            },
        ]
    );
    assert_eq!(hunks.compose(|index| index == 0), b"A\nb\nc\nd\ne\nf");
    assert_eq!(hunks.compose(|index| index == 1), b"a\nb\nc\nd\ne\nf\n");
    assert_eq!(hunks.compose(|_| false), b"a\nb\nc\nd\ne\nf");
    assert_eq!(repository.hunks("binary.bin").await, None);
    assert_eq!(repository.hunks("new.txt").await, None);
    assert_eq!(repository.hunks("missing.txt").await, None);

    repository
        .commit(
            "Last line",
            vec![ChosenFile {
                path: repo_path("text.txt"),
                content: Some(hunks.compose(|index| index == 1)),
            }],
            CommitOptions::default(),
            cx,
        )
        .await
        .unwrap();
    assert_eq!(
        repository.head_blob("text.txt").await,
        b"a\nb\nc\nd\ne\nf\n"
    );
    assert_eq!(repository.hunks("text.txt").await.unwrap().hunks.len(), 1);
}

#[gpui::test]
async fn files_go_back_to_the_last_commit(cx: &mut TestAppContext) {
    let repository = TestRepository::new(cx);
    repository.write("changed.txt", "base\n");
    repository.write("other.txt", "base\n");
    repository.commit_all("base");
    repository.run(&["config", "core.autocrlf", "true"]);
    repository.write("changed.txt", "changed\r\n");
    repository.write("other.txt", "changed\r\n");
    repository.write("new.txt", "new\n");
    repository.run(&["add", "--all"]);

    let head_file = repository
        .git
        .head_file(&repo_path("changed.txt"), &repository.environment)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head_file.content, b"base\r\n");
    assert!(head_file.is_converted);
    assert_eq!(
        repository
            .git
            .head_file(&repo_path("new.txt"), &repository.environment)
            .await
            .unwrap(),
        None
    );

    repository
        .git
        .check_out_from_head(&[repo_path("changed.txt")], &repository.environment)
        .await
        .unwrap();
    repository
        .git
        .reset_index(
            &[repo_path("other.txt"), repo_path("new.txt")],
            &repository.environment,
        )
        .await
        .unwrap();

    assert_eq!(repository.read("changed.txt"), b"base\r\n");
    assert_eq!(repository.read("other.txt"), b"changed\r\n");
    let status = repository.run(&["status", "--porcelain"]);
    assert_eq!(status, " M other.txt\n?? new.txt");
}
