//! The log of several repositories, against real ones: an action reaches the repository of its
//! commit, and nothing changes in the others.

use super::*;
use crate::{
    feather_branches::BranchCommand,
    feather_fields_modal::FieldsModal,
    feather_history::{
        DropCommits,
        tests::{OpenProject, git, open_folders, read, wait_for, write},
    },
    git_graph::{
        CheckOutCommit, CherryPickCommits, CreateBranchHere, ExtendSelectionDown, OpenContextMenu,
        RevertCommits,
    },
    picker_prompt::PickerPrompt,
};
use gpui::{TestAppContext, VisualTestContext};
use pretty_assertions::assert_eq;
use std::path::{Path, PathBuf};

/// A commit with everything in the folder, some minutes after ten o'clock.
#[track_caller]
#[allow(clippy::disallowed_methods)]
fn commit_at(root: &Path, message: &str, minute: u32) {
    git(root, &["add", "--all"]);
    let date = format!("2026-01-02T10:{minute:02}:00Z");
    let output = std::process::Command::new("git")
        .args(["commit", "--quiet", "--allow-empty", "-m", message])
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn configure(root: &Path) {
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(root, &["config", key, value]);
    }
}

/// A folder with repositories, and each commit in a file of its own.
struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    /// Each commit is a message, which names its file too, and a minute.
    fn with(self, name: &str, commits: &[(&str, u32)]) -> Self {
        let root = self.path(name);
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        configure(&root);
        for (message, minute) in commits {
            let file = format!("{}.txt", message.replace(' ', "-"));
            write(&root, &file, &format!("{message}\n"));
            commit_at(&root, message, *minute);
        }
        self
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn state(&self, name: &str) -> String {
        state_of(&self.path(name))
    }
}

/// Everything that an action could change in a repository.
fn state_of(root: &Path) -> String {
    [
        git(root, &["for-each-ref"]),
        git(root, &["rev-parse", "--symbolic-full-name", "HEAD"]),
        git(root, &["log", "-1", "--format=%H"]),
        git(root, &["status", "--porcelain"]),
        git(root, &["stash", "list"]),
    ]
    .join("\n--\n")
}

struct SeveralLog {
    project: OpenProject,
    window: Entity<GitWindow>,
}

/// Opens the log and waits until it has all commits.
async fn open_log<'a>(
    folder: &Folder,
    commit_count: usize,
    cx: &'a mut TestAppContext,
) -> (SeveralLog, &'a mut VisualTestContext) {
    let (project, cx) = open_folders(&[folder.0.path()], cx).await;
    let window = project.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<GitWindow>(window, cx).unwrap()
    });
    let log = SeveralLog { project, window };
    log.wait_for_count(commit_count, cx);
    (log, cx)
}

impl SeveralLog {
    fn graph(&self, cx: &VisualTestContext) -> Entity<GitGraph> {
        self.window
            .read_with(cx, |window, _| window.log.as_ref().unwrap().graph.clone())
    }

    fn tree(&self, cx: &VisualTestContext) -> Entity<BranchTree> {
        self.window
            .read_with(cx, |window, _| window.log.as_ref().unwrap().tree.clone())
    }

    fn filters(&self, cx: &VisualTestContext) -> Entity<LogFilterBar> {
        self.window
            .read_with(cx, |window, _| window.log.as_ref().unwrap().filters.clone())
    }

    fn listed(&self, cx: &VisualTestContext) -> Vec<LogCommit> {
        let has_log = self.window.read_with(cx, |window, _| window.log.is_some());
        if !has_log {
            return Vec::new();
        }
        self.graph(cx)
            .read_with(cx, |graph, _| graph.commits_for_test())
    }

    #[track_caller]
    fn wait_for_count(&self, count: usize, cx: &mut VisualTestContext) {
        wait_for(cx, &format!("{count} commits"), |cx| {
            self.listed(cx).len() == count
        });
    }

    fn repository(&self, name: &str, cx: &VisualTestContext) -> LogRepository {
        self.project
            .project
            .read_with(cx, |_, cx| log_repositories(&self.project.project, cx))
            .into_iter()
            .find(|repository| repository.name.as_str() == name)
            .unwrap_or_else(|| panic!("{name} is not in the project"))
    }

    /// The commits of the log as "repository: message".
    fn messages(&self, folder: &Folder, cx: &VisualTestContext) -> Vec<String> {
        let repositories = self
            .project
            .project
            .read_with(cx, |_, cx| log_repositories(&self.project.project, cx));
        self.listed(cx)
            .into_iter()
            .map(|commit| {
                let repository = repositories
                    .iter()
                    .find(|repository| repository.id == commit.repository)
                    .unwrap();
                let root = folder.path(&repository.name);
                let message = git(
                    &root,
                    &["log", "-1", "--format=%s", &commit.sha.to_string()],
                );
                format!("{}: {message}", repository.name)
            })
            .collect()
    }

    /// Selects the commit of one repository, and only of this one.
    fn select(&self, folder: &Folder, name: &str, revision: &str, cx: &mut VisualTestContext) {
        let commit = LogCommit {
            repository: self.repository(name, cx).id,
            sha: git(&folder.path(name), &["rev-parse", revision])
                .parse()
                .unwrap(),
        };
        self.graph(cx).update_in(cx, |graph, window, cx| {
            graph.select_commit(commit, cx);
            window.focus(&graph.focus_handle(cx), cx);
        });
        // The log can be on its way to its new commits.
        wait_for(cx, "the selected commit", |cx| {
            self.selected(cx) == Some(commit)
                && self
                    .graph(cx)
                    .read_with(cx, |graph, _| graph.has_selection())
        });
    }

    fn selected(&self, cx: &VisualTestContext) -> Option<LogCommit> {
        self.graph(cx)
            .read_with(cx, |graph, _| graph.selected_commit())
    }

    fn show_only(&self, name: &str, cx: &mut VisualTestContext) {
        let folder = self.repository(name, cx).folder;
        self.filters(cx)
            .update(cx, |filters, cx| filters.show_only(&folder, cx));
        cx.run_until_parked();
    }
}

fn three_repositories() -> Folder {
    Folder::new()
        .with("backend", &[("api", 0), ("orders", 20), ("prices", 40)])
        .with("docs", &[("guide", 5), ("index", 25)])
        .with("web", &[("page", 10), ("style", 30), ("cart", 50)])
}

const NAMES: [&str; 3] = ["backend", "docs", "web"];

#[gpui::test]
async fn test_the_commits_of_all_repositories_are_listed_by_date(cx: &mut TestAppContext) {
    let folder = three_repositories();
    // The clock of another computer was behind, so this commit is older than its parent.
    commit_at(&folder.path("docs"), "terms", 15);
    let (log, cx) = open_log(&folder, 9, cx).await;
    assert_eq!(
        log.messages(&folder, cx),
        [
            "web: cart",
            "backend: prices",
            "web: style",
            "backend: orders",
            "docs: terms",
            "docs: index",
            "web: page",
            "docs: guide",
            "backend: api",
        ]
    );
    for name in ["repository-stripe-0-web", "repository-stripe-1-backend"] {
        assert!(cx.debug_bounds(name).is_some(), "{name}");
    }
    // Two commits of one repository have one piece.
    assert!(cx.debug_bounds("repository-stripe-4-docs").is_some());
    assert!(cx.debug_bounds("repository-stripe-5-docs").is_none());

    // A commit in one repository leaves the selected ones of another one selected.
    log.select(&folder, "backend", "HEAD~1", cx);
    let selected = log.selected(cx);
    commit_at(&folder.path("web"), "footer", 55);
    log.wait_for_count(10, cx);
    assert_eq!(log.messages(&folder, cx)[0], "web: footer");
    assert_eq!(log.selected(cx), selected);
    log.graph(cx).read_with(cx, |graph, _| {
        assert_eq!(
            graph.selected_commits_for_test(),
            [selected.unwrap().sha],
            "the row of the selection is another commit"
        );
    });
}

#[gpui::test]
async fn test_an_action_reaches_the_repository_of_its_commit(cx: &mut TestAppContext) {
    let folder = three_repositories();
    let (log, cx) = open_log(&folder, 8, cx).await;
    for name in NAMES {
        let others = || {
            NAMES
                .iter()
                .filter(|other| **other != name)
                .map(|other| folder.state(other))
                .collect::<Vec<_>>()
        };
        let untouched = others();
        let root = folder.path(name);
        let head = git(&root, &["rev-parse", "HEAD"]);

        // Something new on top of the current branch.
        log.select(&folder, name, "HEAD", cx);
        cx.dispatch_action(RevertCommits);
        wait_for(cx, "the revert", |_| {
            git(&root, &["rev-parse", "HEAD~1"]) == head
        });
        log.project.wait_until_idle(cx);
        assert_eq!(others(), untouched, "a revert in {name}");

        // An edit of the history. The new commit has to be in the log before it can be selected.
        let reverted = git(&root, &["rev-parse", "HEAD"]);
        wait_for(cx, "the new commit", |cx| {
            log.listed(cx)
                .iter()
                .any(|commit| commit.sha.to_string() == reverted)
        });
        log.select(&folder, name, "HEAD", cx);
        cx.dispatch_action(DropCommits);
        wait_for(cx, "the question", |cx| cx.has_pending_prompt());
        cx.simulate_prompt_answer("Drop");
        wait_for(cx, "the end of the commit", |_| {
            git(&root, &["rev-parse", "HEAD"]) == head
        });
        log.project.wait_until_idle(cx);
        assert_eq!(others(), untouched, "a drop in {name}");

        // And its way back.
        cx.dispatch_action(zed_actions::toast::RunAction);
        wait_for(cx, "the way back", |_| {
            git(&root, &["rev-parse", "HEAD"]) == reverted
        });
        log.project.wait_until_idle(cx);
        assert_eq!(others(), untouched, "an undo in {name}");

        // A form that is open for a while.
        log.select(&folder, name, "main~2", cx);
        let commit = log.selected(cx).unwrap();
        cx.dispatch_action(CreateBranchHere);
        let form = log.project.wait_for_modal::<FieldsModal>(cx);
        let editor = form.read_with(cx, |form, _| form.field(0).clone());
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text(format!("from-{name}"), window, cx);
        });
        cx.dispatch_action(menu::Confirm);
        wait_for(cx, "the branch", |_| {
            git(&root, &["branch", "--show-current"]) == format!("from-{name}")
        });
        assert_eq!(git(&root, &["rev-parse", "HEAD"]), commit.sha.to_string());
        log.project.wait_until_idle(cx);
        assert_eq!(others(), untouched, "a branch in {name}");
    }
}

#[gpui::test]
async fn test_the_same_hash_in_two_copies_is_two_commits(cx: &mut TestAppContext) {
    let folder = Folder::new().with("original", &[("one", 0), ("two", 10), ("three", 20)]);
    let original = folder.path("original");
    let source = original.to_string_lossy().replace('\\', "/");
    let source = format!("file:///{}", source.trim_start_matches('/'));
    for (name, options) in [("copy", &[][..]), ("shallow", &["--depth", "1"][..])] {
        let target = folder.path(name).to_string_lossy().into_owned();
        let mut arguments = vec!["clone", "--quiet"];
        arguments.extend(options);
        arguments.extend([source.as_str(), target.as_str()]);
        git(folder.0.path(), &arguments);
        configure(&folder.path(name));
    }
    let (log, cx) = open_log(&folder, 7, cx).await;

    let head = git(&original, &["rev-parse", "HEAD"]);
    for (name, others) in [
        ("shallow", ["original", "copy"]),
        ("copy", ["original", "shallow"]),
        ("original", ["copy", "shallow"]),
    ] {
        let untouched = others.map(|other| folder.state(other));
        log.select(&folder, name, &head, cx);
        cx.dispatch_action(CheckOutCommit);
        wait_for(cx, "the question", |cx| cx.has_pending_prompt());
        cx.simulate_prompt_answer("Check Out");
        wait_for(cx, "the commit", |_| {
            git(&folder.path(name), &["branch", "--show-current"]).is_empty()
        });
        log.project.wait_until_idle(cx);
        assert_eq!(
            others.map(|other| folder.state(other)),
            untouched,
            "a checkout in {name}"
        );
    }
}

#[gpui::test]
async fn test_commits_of_different_repositories_say_why_nothing_works(cx: &mut TestAppContext) {
    let folder = three_repositories();
    let (log, cx) = open_log(&folder, 8, cx).await;
    let untouched = NAMES.map(|name| folder.state(name));
    log.select(&folder, "web", "HEAD", cx);
    cx.dispatch_action(ExtendSelectionDown);
    cx.run_until_parked();
    let window = log.window.clone();
    window.read_with(cx, |window, cx| {
        let graph = window.log.as_ref().unwrap().graph.read(cx);
        assert_eq!(graph.selected_commits_for_test().len(), 2);
        assert!(graph.has_commits_of_several_repositories());
    });

    for refused in [
        CherryPickCommits.boxed_clone(),
        RevertCommits.boxed_clone(),
        DropCommits.boxed_clone(),
        crate::git_graph::CompareVersions.boxed_clone(),
    ] {
        cx.update(|window, cx| window.dispatch_action(refused, cx));
        wait_for(cx, "the reason", |cx| cx.has_pending_prompt());
        let (title, _) = cx.pending_prompt().unwrap();
        assert!(title.contains("different repositories"), "{title}");
        cx.simulate_prompt_answer("OK");
        cx.run_until_parked();
    }

    // The menu has the entries, but they do nothing.
    cx.dispatch_action(OpenContextMenu);
    cx.run_until_parked();
    for label in ["Compare Versions", "Cherry-Pick", "Revert", "Drop Commits"] {
        let selector: &'static str = Box::leak(format!("MENU_ITEM-{label}").into_boxed_str());
        let entry = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{label} is not in the menu"));
        cx.simulate_click(entry.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
    }
    assert_eq!(NAMES.map(|name| folder.state(name)), untouched);
}

#[gpui::test]
async fn test_a_branch_of_all_repositories_stands_once_and_is_checked_out_everywhere(
    cx: &mut TestAppContext,
) {
    let folder = three_repositories();
    for name in NAMES {
        let root = folder.path(name);
        git(&root, &["switch", "--quiet", "-c", "topic"]);
        write(&root, "topic.txt", "topic\n");
        commit_at(&root, "topic", 56);
        git(&root, &["switch", "--quiet", "main"]);
    }
    git(&folder.path("web"), &["branch", "only-web"]);
    let (log, cx) = open_log(&folder, 11, cx).await;
    let tree = log.tree(cx);
    wait_for(cx, "the branches", |cx| {
        tree.read_with(cx, |tree, _| tree.names_for_test())
            == ["Local", "main", "topic", "web", "only-web"]
    });

    // A file that Git does not know would be overwritten in one of them.
    write(&folder.path("docs"), "topic.txt", "mine\n");
    let check_out = |cx: &mut VisualTestContext| {
        tree.update_in(cx, |tree, window, cx| {
            tree.run_for_test("refs/heads/topic", BranchCommand::Checkout, window, cx);
        });
    };
    let current = || NAMES.map(|name| git(&folder.path(name), &["branch", "--show-current"]));
    check_out(cx);
    wait_for(cx, "the reason", |cx| cx.has_pending_prompt());
    let (title, detail) = cx.pending_prompt().unwrap();
    assert_eq!(title, "The checkout did not work in docs");
    assert!(detail.contains("Done in: backend"), "{detail}");
    assert!(detail.contains("Not done in: docs, web"), "{detail}");
    cx.simulate_prompt_answer("OK");
    log.project.wait_until_idle(cx);
    assert_eq!(current(), ["topic", "main", "main"]);
    assert_eq!(read(&folder.path("docs"), "topic.txt"), "mine\n");

    std::fs::remove_file(folder.path("docs").join("topic.txt")).unwrap();
    check_out(cx);
    wait_for(cx, "the branches", |_| current() == ["topic"; 3]);
    log.project.wait_until_idle(cx);

    // A branch of one repository acts there only, and filters the log to it.
    let untouched = ["backend", "docs"].map(|name| folder.state(name));
    tree.update_in(cx, |tree, window, cx| {
        tree.run_for_test("refs/heads/only-web", BranchCommand::Checkout, window, cx);
    });
    wait_for(cx, "the branch", |_| current()[2] == "only-web");
    log.project.wait_until_idle(cx);
    assert_eq!(
        ["backend", "docs"].map(|name| folder.state(name)),
        untouched
    );
    tree.update(cx, |tree, cx| {
        tree.activate_for_test(Some("refs/heads/only-web"), cx);
    });
    wait_for(cx, "the commits of the branch", |cx| {
        log.messages(&folder, cx) == ["web: cart", "web: style", "web: page"]
    });
}

#[gpui::test]
async fn test_roots_and_paths_choose_what_is_listed_and_are_remembered(cx: &mut TestAppContext) {
    let folder = three_repositories();
    let (log, cx) = open_log(&folder, 8, cx).await;
    log.show_only("docs", cx);
    wait_for(cx, "the commits of one repository", |cx| {
        log.messages(&folder, cx) == ["docs: index", "docs: guide"]
    });
    // Which repository it is stays visible.
    assert!(cx.debug_bounds("repository-stripe-0-docs").is_some());

    let second = log
        .project
        .workspace
        .update_in(cx, |workspace, window, cx| {
            cx.new(|cx| {
                let mut second = GitWindow::new(workspace, window, cx);
                second.is_active = true;
                second.open_log(window, cx);
                second
            })
        });
    let names = second.read_with(cx, |second, cx| {
        let filters = second.log.as_ref().unwrap().filters.read(cx);
        filters
            .logs()
            .into_iter()
            .map(|log| log.repository.name)
            .collect::<Vec<_>>()
    });
    assert_eq!(names, ["docs"]);
    drop(second);

    log.filters(cx).update_in(cx, |filters, window, cx| {
        filters.ask_for_path(window, cx);
    });
    let form = log.project.wait_for_modal::<FieldsModal>(cx);
    let editor = form.read_with(cx, |form, _| form.field(0).clone());
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("nowhere/a.txt", window, cx);
    });
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    form.read_with(cx, |form, _| {
        assert_eq!(
            form.error(),
            Some("This path is in no repository of the project")
        );
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text(r"backend\orders.txt", window, cx);
    });
    cx.dispatch_action(menu::Confirm);
    wait_for(cx, "the commits of the file", |cx| {
        log.messages(&folder, cx) == ["backend: orders"]
    });

    // A jump to a commit that is not listed shows everything again.
    let commit = LogCommit {
        repository: log.repository("web", cx).id,
        sha: git(&folder.path("web"), &["rev-parse", "HEAD~1"])
            .parse()
            .unwrap(),
    };
    log.window.update_in(cx, |git_window, window, cx| {
        git_window.show_log_of(commit.repository, Some(commit), window, cx);
    });
    wait_for(cx, "the commit", |cx| {
        log.listed(cx).len() == 8
            && log
                .graph(cx)
                .read_with(cx, |graph, _| graph.has_selection())
    });
    assert_eq!(log.selected(cx), Some(commit));
}

#[gpui::test]
async fn test_a_name_that_several_repositories_have_asks_for_one(cx: &mut TestAppContext) {
    let folder = three_repositories();
    git(&folder.path("docs"), &["tag", "printed", "HEAD~1"]);
    let (log, cx) = open_log(&folder, 8, cx).await;
    let go_to = |name: &str, cx: &mut VisualTestContext| {
        log.window.update_in(cx, |git_window, window, cx| {
            git_window.go_to_reference(name.into(), window, cx);
        });
    };
    let sha = |name: &str, revision: &str| git(&folder.path(name), &["rev-parse", revision]);

    go_to("printed", cx);
    wait_for(cx, "the commit of the tag", |cx| {
        log.selected(cx)
            .is_some_and(|commit| commit.sha.to_string() == sha("docs", "HEAD~1"))
    });

    go_to("main", cx);
    let picker = log.project.wait_for_modal::<PickerPrompt>(cx);
    cx.update(|window, cx| window.focus(&picker.focus_handle(cx), cx));
    cx.run_until_parked();
    // In the order of the folders this is the third one.
    cx.dispatch_action(menu::SelectLast);
    cx.dispatch_action(menu::Confirm);
    wait_for(cx, "the commit of the branch", |cx| {
        log.selected(cx).is_some_and(|commit| {
            commit.sha.to_string() == sha("web", "main")
                && commit.repository == log.repository("web", cx).id
        })
    });

    go_to("nowhere", cx);
    wait_for(cx, "the explanation", |cx| cx.has_pending_prompt());
    let (_, detail) = cx.pending_prompt().unwrap();
    assert_eq!(detail, "nowhere is in no repository of this project.");
}

#[gpui::test]
async fn test_a_waiting_operation_is_aborted_where_it_waits(cx: &mut TestAppContext) {
    let folder = three_repositories();
    let web = folder.path("web");
    git(&web, &["switch", "--quiet", "-c", "topic", "HEAD~1"]);
    write(&web, "cart.txt", "another cart\n");
    commit_at(&web, "another cart", 57);
    git(&web, &["switch", "--quiet", "main"]);
    let (log, cx) = open_log(&folder, 9, cx).await;
    // The active repository is another one, and the abort must not go there.
    let backend = log.repository("backend", cx).entity;
    backend.update(cx, |repository, cx| repository.set_as_active_repository(cx));
    cx.run_until_parked();
    let before = NAMES.map(|name| folder.state(name));

    log.select(&folder, "web", "topic", cx);
    cx.dispatch_action(CherryPickCommits);
    let actions = log.project.actions(cx);
    wait_for(cx, "the conflict", |cx| {
        actions.read_with(cx, |actions, _| {
            actions.stopped_operation().is_some() && actions.running().is_none()
        })
    });
    // It is still there after everything was read again.
    for _ in 0..5 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
    }
    let web_entity = log.repository("web", cx).entity;
    actions.read_with(cx, |actions, _| {
        assert_eq!(
            actions.waiting_operation_name(&web_entity),
            Some("cherry-pick")
        );
        assert_eq!(actions.waiting_operation_name(&backend), None);
    });

    actions.update_in(cx, |actions, window, cx| {
        actions.abort_for_test(window, cx);
    });
    wait_for(cx, "the question", |cx| cx.has_pending_prompt());
    let (title, _) = cx.pending_prompt().unwrap();
    assert_eq!(title, "Abort the cherry-pick in web?");
    cx.simulate_prompt_answer("Abort");
    wait_for(cx, "the state before", |_| {
        NAMES.map(|name| folder.state(name)) == before
    });
    log.project.wait_until_idle(cx);
}

#[gpui::test]
async fn test_a_repository_that_disappears_takes_only_its_rows_along(cx: &mut TestAppContext) {
    let folder = three_repositories();
    let roots = NAMES.map(|name| folder.path(name));
    let (project, cx) = open_folders(&roots.each_ref().map(PathBuf::as_path), cx).await;
    let window = project.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<GitWindow>(window, cx).unwrap()
    });
    let log = SeveralLog { project, window };
    log.wait_for_count(8, cx);
    let untouched = ["backend", "docs"].map(|name| folder.state(name));
    log.select(&folder, "web", "HEAD", cx);

    // Its folder leaves the project while Git is at work there.
    cx.dispatch_action(RevertCommits);
    let project = log.project.project.clone();
    project.update(cx, |project, cx| {
        let web = project
            .visible_worktrees(cx)
            .find(|worktree| worktree.read(cx).abs_path().ends_with("web"))
            .unwrap();
        let id = web.read(cx).id();
        project.remove_worktree(id, cx);
    });
    log.wait_for_count(5, cx);
    log.project.wait_until_idle(cx);
    assert_eq!(
        log.messages(&folder, cx),
        [
            "backend: prices",
            "docs: index",
            "backend: orders",
            "docs: guide",
            "backend: api",
        ]
    );
    // Nothing of it is selected any more, and nothing else took its place.
    assert_eq!(log.selected(cx), None);
    log.graph(cx)
        .read_with(cx, |graph, _| assert!(!graph.has_selection()));
    assert_eq!(
        ["backend", "docs"].map(|name| folder.state(name)),
        untouched
    );

    // The selection of a repository that stays survives the end of another one.
    log.select(&folder, "docs", "HEAD~1", cx);
    let selected = log.selected(cx);
    project.update(cx, |project, cx| {
        let backend = project
            .visible_worktrees(cx)
            .find(|worktree| worktree.read(cx).abs_path().ends_with("backend"))
            .unwrap();
        let id = backend.read(cx).id();
        project.remove_worktree(id, cx);
    });
    log.wait_for_count(2, cx);
    wait_for(cx, "the selection", |cx| {
        log.graph(cx)
            .read_with(cx, |graph, _| graph.has_selection())
    });
    assert_eq!(log.selected(cx), selected);
    assert_eq!(
        ["backend", "docs"].map(|name| folder.state(name)),
        untouched
    );
}
