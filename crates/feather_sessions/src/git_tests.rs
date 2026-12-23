//! Tests with real repositories in temporary folders.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_ui::LineCounts;
use collections::HashMap;
use tempfile::TempDir;

use crate::{
    bring_back::{Check, Method, Obstacle, bring_back, check, commit_session_work, merge, squash},
    remove::{find_losses, remove_worktree},
    session::is_cancellation,
    session_changes::count_lines,
    session_git::{SessionGit, Status},
    worktree::{
        Cancellation, CreatedWorktree, WorktreeRequest, create_worktree, discard_worktree, inspect,
    },
};

/// A repository with one commit: `a.txt`, `b.txt` and a `.gitignore`.
struct TestRepository {
    folder: TempDir,
    git: SessionGit,
}

impl TestRepository {
    fn empty() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let checkout = folder.path().join("app");
        fs::create_dir(&checkout).unwrap();
        // The settings of the computer that runs the tests stay out of them.
        let settings = folder.path().join("gitconfig");
        fs::write(
            &settings,
            "[user]\n\tname = Test User\n\temail = test@example.com\n[init]\n\tdefaultBranch = \
             main\n[core]\n\tautocrlf = false\n",
        )
        .unwrap();
        let environment = HashMap::from_iter([
            (
                "GIT_CONFIG_GLOBAL".to_string(),
                settings.to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ]);
        let this = Self {
            git: SessionGit::new("git".into(), checkout, Arc::new(environment), true),
            folder,
        };
        this.run(&["init", "--quiet"]);
        this
    }

    fn new() -> Self {
        let this = Self::empty();
        this.write("a.txt", "one\ntwo\nthree\n");
        this.write("b.txt", "b\n");
        this.write(".gitignore", ".env*\nbuild/\n*.log\n");
        this.commit("First");
        this
    }

    fn root(&self) -> &Path {
        self.git.folder()
    }

    fn write(&self, file: &str, text: &str) {
        write(self.root(), file, text);
    }

    fn read(&self, file: &str) -> String {
        read(self.root(), file)
    }

    fn run(&self, arguments: &[&str]) -> String {
        run(&self.git, arguments)
    }

    fn commit(&self, message: &str) {
        commit(&self.git, message);
    }

    fn worktree_path(&self, name: &str) -> PathBuf {
        self.folder.path().join("worktrees").join(name).join("app")
    }

    fn request(&self, name: &str) -> WorktreeRequest {
        WorktreeRequest {
            path: self.worktree_path(name),
            branch: format!("feather/{name}"),
            base: None,
            take_changes: false,
            files_to_copy: Vec::new(),
        }
    }

    fn create(&self, request: &WorktreeRequest) -> anyhow::Result<CreatedWorktree> {
        smol::block_on(create_worktree(
            &self.git,
            request,
            &Cancellation::default(),
        ))
    }

    /// A session with a change in `a.txt` and a new file, both committed.
    fn session(&self) -> SessionGit {
        let created = self.create(&self.request("task")).unwrap();
        let session = self.git.in_folder(created.path);
        write(session.folder(), "a.txt", "one\nTWO\nthree\n");
        write(session.folder(), "new.txt", "new\n");
        commit(&session, "Work of the session");
        session
    }

    fn check(&self, session: &SessionGit, method: Method) -> Check {
        smol::block_on(check(&self.git, session, method, &[])).unwrap()
    }

    fn assert_no_obstacles(&self, session: &SessionGit, method: Method) {
        let obstacles = self.check(session, method).obstacles;
        assert!(obstacles.is_empty(), "{method:?}: {obstacles:?}");
    }

    fn bring_back(&self, session: &SessionGit, method: Method) -> anyhow::Result<()> {
        smol::block_on(bring_back(
            &self.git,
            session,
            "feather/task",
            method,
            "Message",
            &[],
        ))
    }

    /// Everything that a failure must not change: commits, branches, index and files.
    fn state(&self) -> (String, Status, Vec<(PathBuf, Vec<u8>)>) {
        let references = self.run(&["for-each-ref", "--format=%(refname) %(objectname)"]);
        let head = self.run(&["rev-parse", "HEAD"]);
        let mut files = Vec::new();
        collect_files(self.root(), &mut files);
        files.sort();
        (
            format!("{head}\n{references}"),
            smol::block_on(self.git.status(true)).unwrap(),
            files,
        )
    }

    fn assert_nothing_left(&self) {
        assert_eq!(self.run(&["branch", "--format=%(refname:short)"]), "main");
        let worktrees = self.run(&["worktree", "list", "--porcelain"]);
        assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
        assert!(!self.folder.path().join("worktrees").exists());
        let leftovers = fs::read_dir(self.root().join(".git"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("feather-"))
            .collect::<Vec<_>>();
        assert_eq!(leftovers, Vec::<String>::new());
    }

    fn write_hook(&self, name: &str, script: &str) {
        let path = self.root().join(".git").join("hooks").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

fn collect_files(folder: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|name| name == ".git") {
            continue;
        }
        if path.is_dir() {
            collect_files(&path, files);
        } else {
            let content = fs::read(&path).unwrap();
            files.push((path, content));
        }
    }
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).unwrap()
}

fn run(git: &SessionGit, arguments: &[&str]) -> String {
    smol::block_on(git.run(arguments)).unwrap()
}

fn commit(git: &SessionGit, message: &str) {
    run(git, &["add", "--all"]);
    run(git, &["commit", "--quiet", "-m", message]);
}

fn copy_candidates(repository: &TestRepository, patterns: &[&str]) -> Vec<String> {
    let patterns = patterns
        .iter()
        .map(|pattern| pattern.to_string())
        .collect::<Vec<_>>();
    smol::block_on(inspect(&repository.git, &patterns))
        .unwrap()
        .files_to_copy
}

#[test]
fn test_a_session_gets_a_branch_of_its_own() {
    let repository = TestRepository::new();
    let first = repository.run(&["rev-parse", "HEAD"]);
    repository.run(&["branch", "topic"]);
    repository.write("b.txt", "later\n");
    repository.commit("Second");

    let created = repository
        .create(&WorktreeRequest {
            base: Some("topic".into()),
            ..repository.request("task")
        })
        .unwrap();
    assert_eq!(created.base_sha, first);
    let session = repository.git.in_folder(&created.path);
    assert_eq!(run(&session, &["branch", "--show-current"]), "feather/task");
    assert_eq!(read(&created.path, "b.txt"), "b\n");
    assert_eq!(
        repository.run(&["branch", "--show-current"]),
        "main",
        "the checkout stays on its branch"
    );
}

#[test]
fn test_a_base_that_is_checked_out_elsewhere_and_a_detached_head_work() {
    let repository = TestRepository::new();
    let elsewhere = repository.folder.path().join("elsewhere");
    repository.run(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "topic",
        &elsewhere.to_string_lossy(),
    ]);
    repository
        .create(&WorktreeRequest {
            base: Some("topic".into()),
            ..repository.request("one")
        })
        .unwrap();

    repository.run(&["checkout", "--quiet", "--detach"]);
    let info = smol::block_on(inspect(&repository.git, &[])).unwrap();
    assert_eq!(info.branch, None);
    assert!(info.head.is_some());
    assert!(info.checkouts.iter().any(|(_, branch)| branch == "topic"));
    repository.create(&repository.request("two")).unwrap();
}

#[test]
fn test_a_repository_without_a_commit_is_recognized() {
    let repository = TestRepository::empty();
    repository.write("a.txt", "a\n");
    let info = smol::block_on(inspect(&repository.git, &[".env*".into()])).unwrap();
    assert_eq!(info.head, None);
    assert_eq!(info.uncommitted, ["a.txt"]);
    let error = repository
        .create(&repository.request("task"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("is not a commit"), "{error}");
}

fn count(git: &SessionGit, base: Option<&str>, parts: &[&str]) -> LineCounts {
    let parts = parts
        .iter()
        .map(|part| part.to_string())
        .collect::<Vec<_>>();
    smol::block_on(count_lines(git, base, &parts)).unwrap()
}

#[test]
fn test_all_changes_since_the_start_are_counted() {
    let repository = TestRepository::new();
    let start = repository.run(&["rev-parse", "HEAD"]);
    assert_eq!(
        count(&repository.git, Some(&start), &[]),
        LineCounts::default()
    );

    repository.write("a.txt", "one\nTWO\nthree\n");
    repository.commit("Second");
    repository.write("a.txt", "one\nTWO\nthree\nfour\n");
    repository.run(&["add", "a.txt"]);
    fs::remove_file(repository.root().join("b.txt")).unwrap();
    repository.write("folder/new file.txt", "1\n2\n");
    repository.write("open.txt", "1\n2");
    fs::write(repository.root().join("image.bin"), [0_u8, 10, 10, 10]).unwrap();
    repository.write("build/ignored.txt", "ignored\n");
    let index = fs::read(repository.root().join(".git").join("index")).unwrap();
    assert_eq!(
        count(&repository.git, Some(&start), &[]),
        LineCounts {
            // Two in a.txt, and two in each new file.
            added: 6,
            removed: 2,
        }
    );
    assert_eq!(
        fs::read(repository.root().join(".git").join("index")).unwrap(),
        index,
        "a changed index would ask for the next count"
    );
    assert_eq!(
        count(&repository.git, Some(&start), &["folder"]),
        LineCounts {
            added: 2,
            removed: 0,
        },
        "the project is a folder of the repository"
    );
}

#[test]
fn test_line_endings_are_no_change() {
    let repository = TestRepository::new();
    let start = repository.run(&["rev-parse", "HEAD"]);
    repository.write("a.txt", "one\r\ntwo\r\nthree\r\n");
    assert_eq!(
        count(&repository.git, Some(&start), &[]),
        LineCounts::default()
    );
}

#[test]
fn test_without_a_commit_all_lines_are_new() {
    let repository = TestRepository::empty();
    repository.write("a.txt", "a\n");
    repository.run(&["add", "a.txt"]);
    repository.write("a.txt", "a\nb\n");
    repository.write("new.txt", "new\n");
    assert_eq!(
        count(&repository.git, None, &[]),
        LineCounts {
            added: 3,
            removed: 0,
        }
    );
}

#[test]
fn test_existing_folders_and_branches_are_not_touched() {
    let repository = TestRepository::new();
    let path = repository.worktree_path("task");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("mine.txt"), "mine").unwrap();
    let error = repository
        .create(&repository.request("task"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("exists already"), "{error}");
    assert_eq!(read(&path, "mine.txt"), "mine");

    repository.run(&["branch", "feather/other"]);
    let error = repository
        .create(&repository.request("other"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("exists already"), "{error}");
    assert!(repository.run(&["branch"]).contains("feather/other"));
}

#[test]
fn test_uncommitted_changes_come_along_and_stay() {
    let repository = TestRepository::new();
    repository.write("gone.txt", "gone\n");
    repository.commit("Second");
    repository.write("a.txt", "one\nstaged\nthree\n");
    repository.run(&["add", "a.txt"]);
    repository.write("a.txt", "one\nnot staged\nthree\n");
    fs::remove_file(repository.root().join("gone.txt")).unwrap();
    repository.write("folder/new file.txt", "new\n");
    fs::write(repository.root().join("image.bin"), [0_u8, 159, 146, 150]).unwrap();
    repository.write(".env", "SECRET=1");
    let index = fs::read(repository.root().join(".git").join("index")).unwrap();
    let state = repository.state();

    let created = repository
        .create(&WorktreeRequest {
            take_changes: true,
            ..repository.request("task")
        })
        .unwrap();

    assert_eq!(
        fs::read(repository.root().join(".git").join("index")).unwrap(),
        index,
        "the index is the same byte by byte"
    );
    let session = repository.git.in_folder(&created.path);
    assert_eq!(read(&created.path, "a.txt"), "one\nnot staged\nthree\n");
    assert_eq!(read(&created.path, "folder/new file.txt"), "new\n");
    assert_eq!(
        fs::read(created.path.join("image.bin")).unwrap(),
        [0_u8, 159, 146, 150]
    );
    assert!(!created.path.join("gone.txt").exists());
    assert!(!created.path.join(".env").exists());
    let status = smol::block_on(session.status(false)).unwrap();
    assert_eq!(status.staged, Vec::<String>::new());
    assert_eq!(
        status.uncommitted(),
        ["a.txt", "folder/new file.txt", "gone.txt", "image.bin"]
    );

    smol::block_on(discard_worktree(&repository.git, &created)).unwrap();
    assert_eq!(repository.state(), state);
    repository.assert_nothing_left();
}

#[test]
fn test_changes_with_windows_line_endings_come_along() {
    let repository = TestRepository::new();
    repository.run(&["config", "core.autocrlf", "true"]);
    fs::remove_file(repository.root().join("a.txt")).unwrap();
    repository.run(&["checkout", "--", "a.txt"]);
    assert_eq!(repository.read("a.txt"), "one\r\ntwo\r\nthree\r\n");
    repository.write("a.txt", "one\r\ntwo and more\r\nthree\r\n");
    let created = repository
        .create(&WorktreeRequest {
            take_changes: true,
            ..repository.request("task")
        })
        .unwrap();
    assert_eq!(
        read(&created.path, "a.txt"),
        "one\r\ntwo and more\r\nthree\r\n"
    );
}

#[test]
fn test_a_failed_creation_leaves_nothing_behind() {
    let repository = TestRepository::new();
    repository.write("a.txt", "completely\ndifferent\n");
    repository.commit("Second");
    let first = repository.run(&["rev-parse", "HEAD~1"]);
    repository.write("a.txt", "completely\nnew\n");
    let state = repository.state();

    let error = repository
        .create(&WorktreeRequest {
            base: Some(first),
            take_changes: true,
            ..repository.request("task")
        })
        .unwrap_err();
    assert!(format!("{error:#}").contains("do not fit"), "{error:#}");
    assert_eq!(repository.state(), state);
    repository.assert_nothing_left();
}

#[test]
fn test_a_cancelled_creation_leaves_nothing_behind() {
    let repository = TestRepository::new();
    repository.write("a.txt", "changed\n");
    repository.write(".env", "SECRET=1");
    let state = repository.state();
    let request = WorktreeRequest {
        take_changes: true,
        files_to_copy: vec![".env".into()],
        ..repository.request("task")
    };
    let finished_after = (1..10).find(|steps| {
        let cancellation = Cancellation::after_steps(*steps);
        let result = smol::block_on(create_worktree(&repository.git, &request, &cancellation));
        let is_finished = match &result {
            Ok(created) => {
                smol::block_on(discard_worktree(&repository.git, created)).unwrap();
                true
            }
            Err(error) => {
                assert!(is_cancellation(error), "{error:#}");
                false
            }
        };
        assert_eq!(repository.state(), state);
        repository.assert_nothing_left();
        is_finished
    });
    // Before the worktree, after it, after the changes and after the copied file.
    assert_eq!(finished_after, Some(5));
}

#[test]
fn test_changes_with_conflicts_do_not_come_along() {
    let repository = TestRepository::new();
    repository.run(&["checkout", "--quiet", "-b", "other"]);
    repository.write("a.txt", "one\nother\nthree\n");
    repository.commit("Other");
    repository.run(&["checkout", "--quiet", "main"]);
    repository.write("a.txt", "one\nmain\nthree\n");
    repository.commit("Main");
    let merged = smol::block_on(repository.git.succeeds(&["merge", "--quiet", "other"])).unwrap();
    assert!(!merged);
    let info = smol::block_on(inspect(&repository.git, &[])).unwrap();
    assert_eq!(info.conflicted, ["a.txt"]);

    let error = repository
        .create(&WorktreeRequest {
            take_changes: true,
            ..repository.request("task")
        })
        .unwrap_err()
        .to_string();
    assert!(error.contains("unresolved conflicts"), "{error}");
    assert!(!repository.worktree_path("task").exists());
}

#[test]
fn test_only_matching_ignored_files_are_copied() {
    let repository = TestRepository::new();
    repository.write(".env", "ROOT");
    repository.write("web/.env.local", "WEB");
    repository.write("build/.env", "BUILD");
    repository.write("build/config.json", "{}");
    repository.write("error.log", "log");
    repository.write("notes.txt", "not ignored");

    assert_eq!(
        copy_candidates(&repository, &[".env*"]),
        [".env", "web/.env.local"]
    );
    assert_eq!(copy_candidates(&repository, &[]), Vec::<String>::new());
    assert_eq!(
        copy_candidates(&repository, &["build/config.json", "/web/*"]),
        ["build/config.json", "web/.env.local"]
    );
    // A folder is not a file, and a file that is not ignored is the user's to commit.
    assert_eq!(
        copy_candidates(&repository, &["build", "./build", "notes.txt"]),
        Vec::<String>::new()
    );
    let error = smol::block_on(inspect(&repository.git, &["[".into()]))
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a valid pattern"), "{error}");

    let created = repository
        .create(&WorktreeRequest {
            files_to_copy: copy_candidates(&repository, &[".env*"]),
            ..repository.request("task")
        })
        .unwrap();
    assert_eq!(created.copied_files, [".env", "web/.env.local"]);
    assert_eq!(read(&created.path, "web/.env.local"), "WEB");
    assert!(!created.path.join("build").exists());
}

#[test]
fn test_a_copy_overwrites_nothing() {
    let repository = TestRepository::new();
    repository.write(".env", "tracked on the branch");
    repository.run(&["checkout", "--quiet", "-b", "with-env"]);
    repository.run(&["add", "--force", ".env"]);
    repository.run(&["commit", "--quiet", "-m", "Track the file"]);
    repository.run(&["checkout", "--quiet", "main"]);
    repository.write(".env", "mine");

    let created = repository
        .create(&WorktreeRequest {
            base: Some("with-env".into()),
            files_to_copy: vec![".env".into()],
            ..repository.request("task")
        })
        .unwrap();
    assert_eq!(created.copied_files, Vec::<String>::new());
    assert_eq!(read(&created.path, ".env"), "tracked on the branch");
}

#[cfg(unix)]
#[test]
fn test_links_are_not_followed() {
    let repository = TestRepository::new();
    let outside = repository.folder.path().join("outside");
    write(&outside, ".env", "outside");
    std::os::unix::fs::symlink(outside.join(".env"), repository.root().join(".env")).unwrap();
    std::os::unix::fs::symlink(&outside, repository.root().join("linked")).unwrap();
    assert_eq!(
        copy_candidates(&repository, &[".env*", "linked/.env"]),
        Vec::<String>::new()
    );
}

#[test]
fn test_each_method_brings_the_changes_back() {
    for method in [Method::Merge, Method::Squash, Method::Apply] {
        let repository = TestRepository::new();
        let session = repository.session();
        repository.write("b.txt", "changed here\n");
        repository.commit("Meanwhile");
        // Other changes in the checkout do not get in the way.
        repository.write("untracked.txt", "mine\n");

        repository.assert_no_obstacles(&session, method);
        repository.bring_back(&session, method).unwrap();

        assert_eq!(repository.read("a.txt"), "one\nTWO\nthree\n");
        assert_eq!(repository.read("new.txt"), "new\n");
        assert_eq!(repository.read("b.txt"), "changed here\n");
        assert_eq!(repository.read("untracked.txt"), "mine\n");
        let subject = repository.run(&["log", "-1", "--format=%s by %an <%ae>"]);
        let parents = repository.run(&["log", "-1", "--format=%p"]);
        let status = smol::block_on(repository.git.status(false)).unwrap();
        match method {
            Method::Merge => {
                assert_eq!(subject, "Message by Test User <test@example.com>");
                assert_eq!(parents.split(' ').count(), 2);
                assert_eq!(status.uncommitted(), ["untracked.txt"]);
            }
            Method::Squash => {
                assert_eq!(subject, "Message by Test User <test@example.com>");
                assert_eq!(parents.split(' ').count(), 1);
                assert_eq!(status.uncommitted(), ["untracked.txt"]);
            }
            Method::Apply => {
                assert_eq!(subject, "Meanwhile by Test User <test@example.com>");
                assert_eq!(status.staged, Vec::<String>::new());
                assert_eq!(status.uncommitted(), ["a.txt", "new.txt", "untracked.txt"]);
            }
        }
    }
}

#[test]
fn test_settings_for_merges_do_not_stop_a_squash() {
    let repository = TestRepository::new();
    let session = repository.session();
    repository.run(&["config", "merge.ff", "false"]);
    repository.run(&["config", "merge.autoStash", "true"]);
    repository.bring_back(&session, Method::Squash).unwrap();
    assert_eq!(repository.read("new.txt"), "new\n");
}

#[test]
fn test_changes_in_the_same_files_are_found_before_anything_happens() {
    let repository = TestRepository::new();
    let session = repository.session();
    repository.write("a.txt", "one\ntwo\nmine\n");
    repository.write("new.txt", "mine\n");
    let state = repository.state();
    for method in [Method::Merge, Method::Squash, Method::Apply] {
        assert!(
            repository
                .check(&session, method)
                .obstacles
                .contains(&Obstacle::ChangedInBoth(vec![
                    "a.txt".into(),
                    "new.txt".into()
                ]))
        );
        repository.bring_back(&session, method).unwrap_err();
        assert_eq!(repository.state(), state);
    }
}

#[test]
fn test_an_ignored_file_and_an_unsaved_file_count_as_the_users() {
    let repository = TestRepository::new();
    let created = repository.create(&repository.request("task")).unwrap();
    let session = repository.git.in_folder(&created.path);
    write(session.folder(), "app.log", "from the session");
    run(&session, &["add", "--force", "app.log"]);
    write(session.folder(), "b.txt", "from the session\n");
    commit(&session, "Work");
    // Git itself would overwrite this one.
    repository.write("app.log", "mine");

    let check = smol::block_on(check(
        &repository.git,
        &session,
        Method::Merge,
        &["b.txt".into()],
    ))
    .unwrap();
    assert_eq!(
        check.obstacles,
        [Obstacle::ChangedInBoth(vec![
            "app.log".into(),
            "b.txt".into()
        ])]
    );
}

#[test]
fn test_conflicts_are_named_and_change_nothing() {
    let repository = TestRepository::new();
    let session = repository.session();
    repository.write("a.txt", "one\nmine\nthree\n");
    repository.commit("Mine");
    repository.write("b.txt", "not committed\n");
    let state = repository.state();
    for method in [Method::Merge, Method::Squash, Method::Apply] {
        assert_eq!(
            repository.check(&session, method).obstacles,
            [Obstacle::Conflicts(vec!["a.txt".into()])]
        );
        let error = repository.bring_back(&session, method).unwrap_err();
        assert!(error.to_string().contains("a.txt"));
        assert_eq!(repository.state(), state);
    }

    // An old Git cannot look for conflicts before the merge, which then has to be taken back.
    for error in [
        smol::block_on(merge(&repository.git, "feather/task", "Message")).unwrap_err(),
        smol::block_on(squash(&repository.git, "feather/task", "Message")).unwrap_err(),
    ] {
        assert!(error.to_string().contains("a.txt"), "{error:#}");
        assert_eq!(repository.state(), state);
    }
}

#[test]
fn test_a_refused_commit_changes_nothing() {
    let repository = TestRepository::new();
    let session = repository.session();
    repository.write("b.txt", "not committed\n");
    repository.write_hook("commit-msg", "echo 'No ticket number' >&2\nexit 1");
    let state = repository.state();
    for method in [Method::Merge, Method::Squash] {
        let error = repository.bring_back(&session, method).unwrap_err();
        assert!(
            format!("{error:#}").contains("No ticket number"),
            "{error:#}"
        );
        assert!(!format!("{error:#}").contains("could not be put back"));
        assert_eq!(repository.state(), state);
    }
}

#[test]
fn test_states_of_the_checkout_that_refuse_a_commit() {
    let repository = TestRepository::new();
    let session = repository.session();
    repository.write("b.txt", "staged\n");
    repository.run(&["add", "b.txt"]);
    let staged = [Obstacle::Staged(vec!["b.txt".into()])];
    assert_eq!(repository.check(&session, Method::Merge).obstacles, staged);
    assert_eq!(repository.check(&session, Method::Squash).obstacles, staged);
    // Without a commit the staged file stays staged and alone.
    repository.bring_back(&session, Method::Apply).unwrap();
    let status = smol::block_on(repository.git.status(false)).unwrap();
    assert_eq!(status.staged, ["b.txt"]);

    repository.run(&["reset", "--quiet", "--hard"]);
    repository.run(&["clean", "--quiet", "-fd"]);
    repository.run(&["checkout", "--quiet", "--detach"]);
    assert_eq!(
        repository.check(&session, Method::Merge).obstacles,
        [Obstacle::NoBranch]
    );
    repository.assert_no_obstacles(&session, Method::Apply);
}

#[test]
fn test_uncommitted_work_of_the_session_is_offered_for_a_commit() {
    let repository = TestRepository::new();
    let session = repository.session();
    write(session.folder(), "later.txt", "later\n");
    write(session.folder(), ".env", "SECRET=1");
    assert_eq!(
        repository.check(&session, Method::Merge).obstacles,
        [Obstacle::UncommittedWork(vec!["later.txt".into()])]
    );
    repository.bring_back(&session, Method::Merge).unwrap_err();

    // A refused commit leaves the index of the session as it was.
    repository.write_hook("pre-commit", "exit 1");
    smol::block_on(commit_session_work(&session, "More")).unwrap_err();
    let status = smol::block_on(session.status(false)).unwrap();
    assert_eq!(status.staged, Vec::<String>::new());
    repository.write_hook("pre-commit", "exit 0");

    smol::block_on(commit_session_work(&session, "More")).unwrap();
    assert_eq!(
        run(&session, &["log", "-1", "--format=%s by %an"]),
        "More by Test User"
    );
    repository.bring_back(&session, Method::Merge).unwrap();
    assert_eq!(repository.read("later.txt"), "later\n");
    assert!(!repository.root().join(".env").exists());

    assert_eq!(
        repository.check(&session, Method::Merge).obstacles,
        [Obstacle::NothingToBring]
    );
}

#[test]
fn test_removal_names_and_deletes_what_is_lost() {
    let repository = TestRepository::new();
    let session = repository.session();
    write(session.folder(), "b.txt", "changed\n");
    write(session.folder(), "untracked.txt", "new\n");
    write(session.folder(), ".env", "SECRET=1");
    write(session.folder(), "build/output.txt", "built\n");

    let losses = smol::block_on(find_losses(&session, "feather/task")).unwrap();
    assert_eq!(losses.changed, ["b.txt"]);
    assert_eq!(losses.untracked, ["untracked.txt"]);
    assert_eq!(losses.ignored, [".env", "build/"]);
    assert_eq!(losses.commits.len(), 1);
    assert!(losses.commits[0].ends_with("Work of the session"));

    // A file that appears after the list was shown stops the removal.
    write(session.folder(), "surprise.txt", "new\n");
    let error = smol::block_on(remove_worktree(
        &repository.git,
        &session,
        "feather/task",
        &losses,
        true,
    ))
    .unwrap_err();
    assert!(error.to_string().contains("has changed"));
    assert_eq!(read(session.folder(), "b.txt"), "changed\n");

    let losses = smol::block_on(find_losses(&session, "feather/task")).unwrap();
    let folder = session.folder().to_path_buf();
    smol::block_on(remove_worktree(
        &repository.git,
        &session,
        "feather/task",
        &losses,
        true,
    ))
    .unwrap();
    assert!(!folder.exists());
    assert_eq!(
        repository.run(&["branch", "--format=%(refname:short)"]),
        "main"
    );
}

#[test]
fn test_removal_can_keep_the_branch_and_never_touches_the_checkout() {
    let repository = TestRepository::new();
    let session = repository.session();
    let head = run(&session, &["rev-parse", "HEAD"]);
    let losses = smol::block_on(find_losses(&session, "feather/task")).unwrap();
    smol::block_on(remove_worktree(
        &repository.git,
        &session,
        "feather/task",
        &losses,
        false,
    ))
    .unwrap();
    assert!(!session.folder().exists());
    assert_eq!(repository.run(&["rev-parse", "feather/task"]), head);

    let error = smol::block_on(find_losses(&repository.git, "main")).unwrap_err();
    assert!(error.to_string().contains("not a worktree"));
}

#[test]
fn test_nothing_is_lost_after_a_merge() {
    let repository = TestRepository::new();
    let session = repository.session();
    repository.bring_back(&session, Method::Merge).unwrap();
    let losses = smol::block_on(find_losses(&session, "feather/task")).unwrap();
    assert!(losses.is_empty());
}
