//! The dialogs for push, update and merge against real repositories: a cancelled dialog changes
//! nothing, and nothing that was not committed is lost.

use super::*;
use crate::{
    feather_branches_dialogs::{GitOptionsDialog, MergeBranch},
    feather_fields_modal::{FieldsModal, ModalField},
    feather_git_window::{GitWindow, git_actions},
    feather_history::tests::{assert_in_window, small_window_at_a_large_zoom},
    feather_update::{
        CommitListView, UpdateDialog, UpdateProjectOptions, WaitingPlace, open_update_project,
    },
};
use ::fs::RealFs;
use gpui::{KeyUpEvent, Keystroke, TestAppContext, VisualTestContext};
use pretty_assertions::assert_eq;
use project::Project;
use settings::{DEFAULT_KEYMAP_PATH, KeymapFile, SettingsStore};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};
use workspace::{MultiWorkspace, NotificationLog, feather_side_windows::open_for_test};

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const POLL_COUNT: usize = 1500;

#[track_caller]
#[allow(clippy::disallowed_methods)]
fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(arguments)
        .current_dir(directory)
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

fn configure(repository: &Path) {
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(repository, &["config", key, value]);
    }
}

/// A bare repository as the remote, the project, and the repository of somebody else.
struct Repositories {
    directory: tempfile::TempDir,
}

impl Repositories {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let this = Self { directory };
        fs::create_dir_all(this.origin()).unwrap();
        fs::create_dir_all(this.work()).unwrap();
        git(&this.origin(), &["init", "--quiet", "--bare", "-b", "main"]);
        git(&this.work(), &["init", "--quiet", "-b", "main"]);
        configure(&this.work());
        let origin = this.origin().to_string_lossy().into_owned();
        git(&this.work(), &["remote", "add", "origin", &origin]);
        write(&this.work(), "a.txt", "one\n");
        write(&this.work(), "b.txt", "base\n");
        commit(&this.work(), "base");
        git(
            &this.work(),
            &["push", "--quiet", "--set-upstream", "origin", "main"],
        );
        // The files of the clone must be checked out without a change of their line breaks.
        git(
            this.directory.path(),
            &[
                "clone",
                "--quiet",
                "--config",
                "core.autocrlf=false",
                &origin,
                "other",
            ],
        );
        configure(&this.other());
        this
    }

    fn work(&self) -> PathBuf {
        self.directory.path().join("work")
    }

    fn other(&self) -> PathBuf {
        self.directory.path().join("other")
    }

    fn origin(&self) -> PathBuf {
        self.directory.path().join("origin.git")
    }

    /// Somebody else commits a file on a branch and pushes it.
    #[track_caller]
    fn push_from_other(&self, branch: &str, path: &str, content: &str, message: &str) {
        git(&self.other(), &["fetch", "--quiet", "origin"]);
        git(&self.other(), &["checkout", "--quiet", branch]);
        git(
            &self.other(),
            &["reset", "--quiet", "--hard", &format!("origin/{branch}")],
        );
        write(&self.other(), path, content);
        commit(&self.other(), message);
        git(&self.other(), &["push", "--quiet", "origin", branch]);
    }
}

#[track_caller]
fn write(root: &Path, path: &str, content: &str) {
    fs::write(root.join(path), content).unwrap();
}

#[track_caller]
fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

#[track_caller]
fn commit(root: &Path, message: &str) {
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", message]);
}

fn init_test(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        language_model::init(cx);
        editor::init(cx);
        crate::init(cx);
    });
}

/// Git, the disk and the file watcher answer in real time.
#[track_caller]
fn wait_for(
    cx: &mut VisualTestContext,
    what: &str,
    mut is_done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..POLL_COUNT {
        cx.run_until_parked();
        if is_done(cx) {
            return;
        }
        cx.executor().advance_clock(Duration::from_millis(100));
        std::thread::sleep(POLL_INTERVAL);
    }
    panic!("waited too long for {what}");
}

async fn open<'a>(
    repositories: &Repositories,
    cx: &'a mut TestAppContext,
) -> (
    Entity<Project>,
    Entity<Workspace>,
    &'a mut VisualTestContext,
) {
    init_test(cx);
    let work = repositories.work();
    let project = Project::test(RealFs::new(None, cx.executor()), [work.as_path()], cx).await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    workspace.update_in(cx, |workspace, window, cx| {
        let git_window = cx.new(|cx| GitWindow::new(workspace, window, cx));
        workspace.add_panel(git_window, window, cx);
    });
    wait_for(cx, "the branch", |cx| {
        project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .is_some_and(|repository| repository.read(cx).branch.is_some())
        })
    });
    (project, workspace, cx)
}

fn actions(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<GitActions> {
    workspace.read_with(cx, |workspace, cx| git_actions(workspace, cx).unwrap())
}

#[track_caller]
fn wait_until_idle(actions: &Entity<GitActions>, cx: &mut VisualTestContext) {
    wait_for(cx, "the Git operation", |cx| {
        actions.read_with(cx, |actions, _| actions.running().is_none())
    });
}

fn open_dialog_of_push(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<PushDialog> {
    workspace.update_in(cx, |workspace, window, cx| {
        open_push(workspace, window, cx);
    });
    cx.run_until_parked();
    let dialog = workspace
        .read_with(cx, |workspace, cx| workspace.active_modal::<PushDialog>(cx))
        .expect("the Push dialog is not open");
    wait_for(cx, "the commits", |cx| {
        dialog.read_with(cx, |dialog, _| matches!(dialog.plan(0), Some(Ok(_))))
    });
    dialog
}

fn has_dialog<V: ModalView>(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<V>(cx).is_some()
    })
}

#[gpui::test]
async fn test_cancel_pushes_nothing_and_push_pushes(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    write(&repositories.work(), "c.txt", "two\n");
    commit(&repositories.work(), "second");
    let before = git(&repositories.origin(), &["rev-parse", "main"]);
    let (_project, workspace, cx) = open(&repositories, cx).await;

    let dialog = open_dialog_of_push(&workspace, cx);
    let plan = dialog
        .read_with(cx, |dialog, _| dialog.plan(0))
        .and_then(Result::ok)
        .unwrap();
    assert_eq!(plan.commits.len(), 1);
    assert_eq!(plan.commits[0].subject, "second");
    dialog.update(cx, |dialog, cx| dialog.show_first_difference(cx));
    wait_for(cx, "the difference", |cx| {
        dialog.read_with(cx, |dialog, _| {
            dialog
                .difference()
                .is_some_and(|lines| lines.iter().any(|line| line.as_str() == "+two"))
        })
    });

    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert!(!has_dialog::<PushDialog>(&workspace, cx));
    assert_eq!(git(&repositories.origin(), &["rev-parse", "main"]), before);

    open_dialog_of_push(&workspace, cx);
    cx.dispatch_action(menu::Confirm);
    let head = git(&repositories.work(), &["rev-parse", "HEAD"]);
    wait_for(cx, "the push", |_| {
        git(&repositories.origin(), &["rev-parse", "main"]) == head
    });
}

#[gpui::test]
async fn test_push_and_update_fit_a_small_window_at_a_large_zoom(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    write(&repositories.work(), "c.txt", "two\n");
    commit(&repositories.work(), "second");
    let (_project, workspace, cx) = open(&repositories, cx).await;
    open_dialog_of_push(&workspace, cx);
    small_window_at_a_large_zoom(cx);

    assert_in_window("push-title", cx);
    assert_in_window("push-lists", cx);
    assert_in_window("push-button", cx);
    let lists = cx.debug_bounds("push-lists").unwrap();
    assert!(lists.size.height >= px(100.), "{lists:?}");
    assert!(lists.bottom() <= cx.debug_bounds("push-button").unwrap().top());

    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    workspace.update_in(cx, |workspace, window, cx| {
        open_update_project(workspace, window, cx);
    });
    cx.run_until_parked();
    assert_in_window("update-title", cx);
    assert_in_window("update-buttons", cx);
}

#[gpui::test]
async fn test_a_failed_save_does_not_hide_what_was_pushed(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    repositories.push_from_other("main", "c.txt", "theirs\n", "theirs");
    git(&work, &["branch", "side"]);
    write(&work, "d.txt", "mine\n");
    commit(&work, "mine");
    let (project, workspace, cx) = open(&repositories, cx).await;
    let actions = actions(&workspace, cx);
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(work.join("b.txt"), cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "unsaved ")], None, cx);
    });
    write(&work, "b.txt", "changed elsewhere\n");
    wait_for(cx, "the file watcher", |cx| {
        buffer.read_with(cx, |buffer, _| buffer.has_conflict())
    });

    let repository = project.read_with(cx, |project, cx| project.active_repository(cx).unwrap());
    // The second one is rejected, and its update cannot save.
    let jobs = ["side", "main"]
        .into_iter()
        .map(|branch| PushJob {
            repository: repository.clone(),
            request: PushRequest {
                remote: "origin".into(),
                source: format!("refs/heads/{branch}"),
                destination: format!("refs/heads/{branch}"),
                set_upstream: false,
                force_from: None,
                tags: None,
                protected_branches: Vec::new(),
            },
            commits: 0,
        })
        .collect::<Vec<_>>();
    actions.update_in(cx, |actions, window, cx| {
        actions.push_commits(jobs, window, cx);
    });
    let id = workspace.entity_id();
    let failure = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            NotificationLog::entries(id, cx)
                .into_iter()
                .find(|entry| entry.record.text.starts_with("Push failed"))
        })
    };
    wait_for(cx, "the message", |cx| failure(cx).is_some());
    // The toast has room for one line, and "View Log" has all of it.
    let view_log = failure(cx)
        .and_then(|entry| {
            entry
                .record
                .actions
                .first()
                .map(|action| action.run.clone())
        })
        .expect("the toast offers the log");
    cx.update(|window, cx| view_log(window, cx));
    cx.run_until_parked();
    let detail = workspace.read_with(cx, |workspace, cx| {
        let log = workspace.active_item_as::<editor::Editor>(cx);
        log.expect("the log is open").read(cx).text(cx)
    });
    assert!(detail.contains("Pushed to origin/side"), "{detail}");
    assert!(
        detail.contains("Nothing was pushed to origin/main"),
        "{detail}"
    );
    assert!(detail.contains("b.txt"), "{detail}");
}

#[gpui::test]
async fn test_pull_knows_a_remote_with_a_slash_in_its_name(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    git(
        &repositories.work(),
        &["remote", "rename", "origin", "team/fork"],
    );
    let (_project, workspace, cx) = open(&repositories, cx).await;
    workspace.update_in(cx, |workspace, window, cx| {
        crate::feather_branches_dialogs::open_pull(workspace, window, cx);
    });
    cx.run_until_parked();
    let dialog = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<GitOptionsDialog>(cx)
        })
        .expect("the Pull dialog is not open");
    let editor = dialog.read_with(cx, |dialog, _| dialog.branch_editor());
    wait_for(cx, "the remotes", |cx| {
        editor.read_with(cx, |editor, cx| editor.text(cx) == "main")
    });
}

#[gpui::test]
async fn test_a_force_push_names_what_is_lost_and_asks(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    git(&work, &["checkout", "--quiet", "-b", "topic"]);
    write(&work, "c.txt", "mine\n");
    commit(&work, "mine");
    git(
        &work,
        &["push", "--quiet", "--set-upstream", "origin", "topic"],
    );
    repositories.push_from_other("topic", "d.txt", "theirs\n", "their work");
    git(
        &work,
        &["commit", "--quiet", "--amend", "-m", "mine, changed"],
    );
    git(&work, &["fetch", "--quiet", "origin"]);
    let theirs = git(&repositories.origin(), &["rev-parse", "topic"]);
    let (_project, workspace, cx) = open(&repositories, cx).await;

    let dialog = open_dialog_of_push(&workspace, cx);
    assert!(dialog.read_with(cx, |dialog, _| dialog.can_force_push()));
    dialog.update_in(cx, |dialog, window, cx| dialog.force_push(window, cx));
    let (title, detail) = cx.pending_prompt().expect("there is no question");
    assert_eq!(title, "Force push to origin/topic?");
    assert!(detail.contains("their work"), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(has_dialog::<PushDialog>(&workspace, cx));
    assert_eq!(git(&repositories.origin(), &["rev-parse", "topic"]), theirs);

    dialog.update_in(cx, |dialog, window, cx| dialog.force_push(window, cx));
    cx.simulate_prompt_answer("Force Push");
    let head = git(&work, &["rev-parse", "HEAD"]);
    wait_for(cx, "the push", |_| {
        git(&repositories.origin(), &["rev-parse", "topic"]) == head
    });
}

#[gpui::test]
async fn test_update_project_keeps_uncommitted_changes(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    repositories.push_from_other("main", "c.txt", "theirs\n", "theirs");
    write(&work, "a.txt", "edited\n");
    let before = git(&work, &["rev-parse", "HEAD"]);
    let (_project, workspace, cx) = open(&repositories, cx).await;

    workspace.update_in(cx, |workspace, window, cx| {
        open_update_project(workspace, window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert!(!has_dialog::<UpdateDialog>(&workspace, cx));
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), before);
    assert_eq!(read(&work, "a.txt"), "edited\n");

    workspace.update_in(cx, |workspace, window, cx| {
        open_update_project(workspace, window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    wait_for(cx, "the list of what came", |cx| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.active_item_as::<CommitListView>(cx).is_some()
        })
    });
    assert_eq!(read(&work, "c.txt"), "theirs\n");
    assert_eq!(read(&work, "a.txt"), "edited\n");
    assert_eq!(git(&work, &["stash", "list"]), "");
    let subjects = workspace.read_with(cx, |workspace, cx| {
        let view = workspace.active_item_as::<CommitListView>(cx).unwrap();
        view.read(cx).sections()[0]
            .commits
            .iter()
            .map(|commit| commit.subject.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(subjects, ["theirs"]);
}

#[gpui::test]
async fn test_abort_after_a_conflict_brings_the_changes_back(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    repositories.push_from_other("main", "a.txt", "theirs\n", "theirs");
    write(&work, "a.txt", "mine\n");
    commit(&work, "mine");
    write(&work, "b.txt", "uncommitted\n");
    let (_project, workspace, cx) = open(&repositories, cx).await;
    let actions = actions(&workspace, cx);

    workspace.update_in(cx, |workspace, window, cx| {
        open_update_project(workspace, window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    wait_for(cx, "the conflict", |cx| {
        actions.read_with(cx, |actions, _| {
            actions.running().is_none() && actions.stopped_operation().is_some()
        })
    });
    assert_eq!(read(&work, "b.txt"), "base\n");
    assert!(git(&work, &["stash", "list"]).contains("before Update Project"));

    actions.update_in(cx, |actions, window, cx| {
        actions.abort_for_test(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Abort");
    wait_until_idle(&actions, cx);
    assert_eq!(read(&work, "a.txt"), "mine\n");
    assert_eq!(read(&work, "b.txt"), "uncommitted\n");
    assert_eq!(git(&work, &["stash", "list"]), "");
}

/// Stops an update at a conflict while an uncommitted change waits in the stash.
#[track_caller]
fn stop_update(
    workspace: &Entity<Workspace>,
    actions: &Entity<GitActions>,
    cx: &mut VisualTestContext,
) {
    workspace.update_in(cx, |workspace, window, cx| {
        open_update_project(workspace, window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    wait_for(cx, "the conflict", |cx| {
        actions.read_with(cx, |actions, _| {
            actions.running().is_none() && actions.stopped_operation().is_some()
        })
    });
}

#[gpui::test]
async fn test_changes_come_back_after_a_restart(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    repositories.push_from_other("main", "a.txt", "theirs\n", "theirs");
    write(&work, "a.txt", "mine\n");
    commit(&work, "mine");
    write(&work, "b.txt", "uncommitted\n");
    let (_project, workspace, cx) = open(&repositories, cx).await;
    let actions = actions(&workspace, cx);
    let forget = |cx: &mut VisualTestContext| {
        // What a restart leaves of the window.
        actions.update(cx, |actions, _| {
            assert!(actions.saved_changes.drain().next().is_some());
            actions.searched_for_waiting.clear();
        });
    };

    stop_update(&workspace, &actions, cx);
    forget(cx);
    actions.update_in(cx, |actions, window, cx| {
        actions.abort_for_test(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Abort");
    wait_until_idle(&actions, cx);
    assert_eq!(read(&work, "b.txt"), "uncommitted\n");
    assert_eq!(git(&work, &["stash", "list"]), "");

    // The merge ends in a terminal, so nobody brings the changes back.
    stop_update(&workspace, &actions, cx);
    forget(cx);
    git(&work, &["merge", "--abort"]);
    let count = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, _| workspace.notification_ids().len())
    };
    assert_eq!(count(cx), 0);
    let look = |cx: &mut VisualTestContext| {
        actions.update(cx, |actions, cx| actions.look_for_waiting_changes(cx));
    };
    look(cx);
    wait_for(cx, "the message", |cx| count(cx) == 1);
    assert_eq!(read(&work, "b.txt"), "base\n");
    assert!(git(&work, &["stash", "list"]).contains("before Update Project"));
}

#[gpui::test]
async fn test_an_error_that_names_a_stash_is_shown_as_it_is(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let (_project, workspace, cx) = open(&repositories, cx).await;
    let actions = actions(&workspace, cx);
    actions.update_in(cx, |actions, window, cx| {
        let error = git::repository::ChangesAreAside(
            "Your local changes to the following files would be overwritten by merge:\n\ta.txt\n\n\
             Your uncommitted changes are in the stash \"before\"."
                .into(),
        );
        actions.report_error("update", error.into(), window, cx);
    });
    let (_, detail) = cx.pending_prompt().expect("the user is told");
    assert!(detail.contains("in the stash \"before\""), "{detail}");
}

#[gpui::test]
async fn test_merge_saves_the_editors_first(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    git(&work, &["checkout", "--quiet", "-b", "feature"]);
    write(&work, "c.txt", "feature\n");
    commit(&work, "feature");
    git(&work, &["checkout", "--quiet", "main"]);
    let (project, workspace, cx) = open(&repositories, cx).await;
    let actions = actions(&workspace, cx);
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(work.join("b.txt"), cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "unsaved ")], None, cx);
    });

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<GitWindow>(window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(MergeBranch);
    cx.run_until_parked();
    let dialog = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<GitOptionsDialog>(cx)
        })
        .expect("the Merge dialog is not open");
    let editor = dialog.read_with(cx, |dialog, _| dialog.branch_editor());
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("feature", window, cx);
    });
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    wait_until_idle(&actions, cx);
    assert_eq!(read(&work, "c.txt"), "feature\n");
    assert_eq!(read(&work, "b.txt"), "unsaved base\n");
}

#[gpui::test]
async fn test_update_does_not_overwrite_a_file_changed_elsewhere(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    repositories.push_from_other("main", "c.txt", "theirs\n", "theirs");
    let before = git(&work, &["rev-parse", "HEAD"]);
    let (project, workspace, cx) = open(&repositories, cx).await;
    let actions = actions(&workspace, cx);
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(work.join("b.txt"), cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "unsaved ")], None, cx);
    });
    write(&work, "b.txt", "changed elsewhere\n");
    wait_for(cx, "the file watcher", |cx| {
        buffer.read_with(cx, |buffer, _| buffer.has_conflict())
    });

    workspace.update_in(cx, |workspace, window, cx| {
        open_update_project(workspace, window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    wait_until_idle(&actions, cx);
    assert_eq!(read(&work, "b.txt"), "changed elsewhere\n");
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), before);
}

#[gpui::test]
async fn test_an_update_can_stop_asking_and_asks_again(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    let (_project, workspace, cx) = open(&repositories, cx).await;
    let actions = actions(&workspace, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        open_update_project(workspace, window, cx);
    });
    cx.run_until_parked();
    let dialog = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<UpdateDialog>(cx)
        })
        .expect("the dialog is open");
    dialog.update(cx, |dialog, cx| {
        // The shelf is in the Commit window, which this crate does not have.
        assert_eq!(dialog.place, WaitingPlace::Stash);
        dialog.is_silent = true;
        cx.notify();
    });
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    wait_until_idle(&actions, cx);

    repositories.push_from_other("main", "c.txt", "theirs\n", "theirs");
    workspace.update_in(cx, |workspace, window, cx| {
        open_update_project(workspace, window, cx);
    });
    cx.run_until_parked();
    assert!(!has_dialog::<UpdateDialog>(&workspace, cx));
    wait_for(cx, "the update", |_| work.join("c.txt").exists());
    wait_until_idle(&actions, cx);

    cx.dispatch_action(UpdateProjectOptions);
    cx.run_until_parked();
    assert!(has_dialog::<UpdateDialog>(&workspace, cx));
}

/// Another window of the same project.
fn open_side_window(cx: &mut VisualTestContext) -> (Entity<Workspace>, VisualTestContext) {
    let main_window = cx
        .update(|window, _| window.window_handle())
        .downcast::<MultiWorkspace>()
        .unwrap();
    let (side_window, side) = open_for_test(main_window, cx);
    (side, VisualTestContext::from_window(side_window.into(), cx))
}

#[gpui::test]
async fn test_a_side_window_shows_the_git_dialogs(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    write(&repositories.work(), "c.txt", "two\n");
    commit(&repositories.work(), "second");
    let (project, main, cx) = open(&repositories, cx).await;
    let actions = actions(&main, cx);
    let (side, mut side_cx) = open_side_window(cx);
    let side_cx = &mut side_cx;
    assert!(
        side.read_with(side_cx, |side, cx| git_actions(side, cx).as_ref()
            == Some(&actions))
    );

    open_dialog_of_push(&side, side_cx);
    assert!(!has_dialog::<PushDialog>(&main, side_cx));

    side.update_in(side_cx, |side, window, cx| {
        crate::feather_stash::open_stash_dialog(side, window, cx);
    });
    side_cx.run_until_parked();
    assert!(has_dialog::<crate::feather_stash::StashDialog>(
        &side, side_cx
    ));

    // What an operation asks comes in the window where it began.
    let repository = project.read_with(side_cx, |project, cx| {
        project.active_repository(cx).unwrap()
    });
    side_cx.update(|window, cx| {
        actions.update(cx, |actions, cx| {
            actions.create_branch("HEAD".into(), "main", repository, window, cx);
        });
    });
    side_cx.run_until_parked();
    assert!(has_dialog::<crate::feather_fields_modal::FieldsModal>(
        &side, side_cx
    ));
    assert!(!has_dialog::<crate::feather_fields_modal::FieldsModal>(
        &main, side_cx
    ));
}

#[gpui::test]
async fn test_an_update_ends_in_another_window_than_it_began(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    repositories.push_from_other("main", "a.txt", "theirs\n", "theirs");
    write(&work, "a.txt", "mine\n");
    commit(&work, "mine");
    write(&work, "b.txt", "uncommitted\n");
    let (_project, main, cx) = open(&repositories, cx).await;
    let main_actions = actions(&main, cx);
    stop_update(&main, &main_actions, cx);

    let (side, mut side_cx) = open_side_window(cx);
    let side_cx = &mut side_cx;
    let git_window = side.update_in(side_cx, |side, window, cx| {
        cx.new(|cx| GitWindow::new(side, window, cx))
    });
    let side_actions = actions(&side, side_cx);
    side_actions.read_with(side_cx, |actions, _| {
        assert_eq!(actions.saved_changes.len(), 1);
    });
    side_cx.update(|window, cx| {
        side_actions.update(cx, |actions, cx| actions.abort_for_test(window, cx));
    });
    side_cx.run_until_parked();
    side_cx.simulate_prompt_answer("Abort");
    wait_until_idle(&side_actions, side_cx);
    drop(git_window);
    assert_eq!(read(&work, "a.txt"), "mine\n");
    assert_eq!(read(&work, "b.txt"), "uncommitted\n");
    assert_eq!(git(&work, &["stash", "list"]), "");
}

#[gpui::test]
async fn test_an_operation_ends_after_its_window_was_closed(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let (project, main, cx) = open(&repositories, cx).await;
    let actions = actions(&main, cx);
    let (side, mut side_cx) = open_side_window(cx);
    let repository = project.read_with(cx, |project, cx| project.active_repository(cx).unwrap());
    let (finish, finished) = futures::channel::oneshot::channel::<()>();
    side_cx.update(|window, cx| {
        actions.update(cx, |actions, cx| {
            actions.perform("test", repository, window, cx, async move |_, _| {
                finished.await?;
                Err(git::repository::ChangesAreAside("It did not work".into()).into())
            });
        });
    });
    cx.run_until_parked();
    assert!(actions.read_with(cx, |actions, _| actions.is_running()));
    drop(side);
    side_cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    finish.send(()).unwrap();
    wait_until_idle(&actions, cx);
    assert!(cx.has_pending_prompt());
}

/// The keys of the dialogs, as far as this crate knows their actions.
fn bind_keys(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        for path in [
            DEFAULT_KEYMAP_PATH,
            "keymaps/feather/default.json",
            "keymaps/feather/git_history.json",
        ] {
            cx.bind_keys(KeymapFile::load_asset_allow_partial_failure(path, cx).unwrap());
        }
    });
}

/// A focused button is pressed when the key is let go.
fn press_enter(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("enter");
    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn test_tab_reaches_the_buttons_of_a_form(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let (_project, workspace, cx) = open(&repositories, cx).await;
    bind_keys(cx);
    let pressed = Rc::new(RefCell::new(Vec::new()));
    let open_form = |cx: &mut VisualTestContext| {
        let pressed = pressed.clone();
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                FieldsModal::new(
                    "Form",
                    vec![ModalField {
                        label: "Name",
                        placeholder: "name",
                        initial_text: String::new(),
                    }],
                    vec!["Go"],
                    move |_, button, _, _| {
                        pressed.borrow_mut().push(button);
                        Ok(())
                    },
                    window,
                    cx,
                )
            });
        });
        cx.run_until_parked();
    };

    // Enter on "Cancel" cancels and does not use the form.
    open_form(cx);
    cx.simulate_keystrokes("tab");
    press_enter(cx);
    assert!(!has_dialog::<FieldsModal>(&workspace, cx));
    assert_eq!(*pressed.borrow(), Vec::<usize>::new());

    open_form(cx);
    cx.simulate_keystrokes("tab tab");
    press_enter(cx);
    assert!(!has_dialog::<FieldsModal>(&workspace, cx));
    assert_eq!(*pressed.borrow(), [0]);
}

#[gpui::test]
async fn test_tab_reaches_the_buttons_of_the_push_dialog(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    write(&repositories.work(), "c.txt", "two\n");
    commit(&repositories.work(), "second");
    let before = git(&repositories.origin(), &["rev-parse", "main"]);
    let (_project, workspace, cx) = open(&repositories, cx).await;
    bind_keys(cx);

    // The field of the target, "Push tags" and then "Cancel".
    open_dialog_of_push(&workspace, cx);
    cx.simulate_keystrokes("tab tab tab");
    press_enter(cx);
    assert!(!has_dialog::<PushDialog>(&workspace, cx));
    assert_eq!(git(&repositories.origin(), &["rev-parse", "main"]), before);

    open_dialog_of_push(&workspace, cx);
    cx.simulate_keystrokes("tab tab tab tab");
    press_enter(cx);
    let head = git(&repositories.work(), &["rev-parse", "HEAD"]);
    wait_for(cx, "the push", |_| {
        git(&repositories.origin(), &["rev-parse", "main"]) == head
    });
}

#[gpui::test]
async fn test_tab_reaches_the_buttons_of_the_merge_dialog(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    git(&work, &["checkout", "--quiet", "-b", "feature"]);
    write(&work, "c.txt", "feature\n");
    commit(&work, "feature");
    git(&work, &["checkout", "--quiet", "main"]);
    let (_project, workspace, cx) = open(&repositories, cx).await;
    bind_keys(cx);
    let actions = actions(&workspace, cx);
    let open_merge = |cx: &mut VisualTestContext| {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.focus_panel::<GitWindow>(window, cx);
        });
        cx.run_until_parked();
        cx.dispatch_action(MergeBranch);
        cx.run_until_parked();
        let dialog = workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_modal::<GitOptionsDialog>(cx)
            })
            .expect("the Merge dialog is not open");
        let editor = dialog.read_with(cx, |dialog, _| dialog.branch_editor());
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text("feature", window, cx);
        });
        cx.run_until_parked();
    };

    // Seven check boxes come between the field and "Cancel".
    open_merge(cx);
    cx.simulate_keystrokes("tab tab tab tab tab tab tab tab");
    press_enter(cx);
    assert!(!has_dialog::<GitOptionsDialog>(&workspace, cx));
    wait_until_idle(&actions, cx);
    assert!(!work.join("c.txt").exists());

    open_merge(cx);
    cx.simulate_keystrokes("tab tab tab tab tab tab tab tab tab");
    press_enter(cx);
    wait_for(cx, "the merge", |_| work.join("c.txt").exists());
    wait_until_idle(&actions, cx);
}

#[gpui::test]
async fn test_tab_reaches_the_buttons_of_update_project(cx: &mut TestAppContext) {
    let repositories = Repositories::new();
    let work = repositories.work();
    repositories.push_from_other("main", "c.txt", "theirs\n", "theirs");
    let (_project, workspace, cx) = open(&repositories, cx).await;
    bind_keys(cx);
    let actions = actions(&workspace, cx);
    let open_update = |cx: &mut VisualTestContext| {
        workspace.update_in(cx, |workspace, window, cx| {
            open_update_project(workspace, window, cx);
        });
        cx.run_until_parked();
    };

    // Merge, Rebase, Stash and "Do not ask again" come before "Cancel".
    open_update(cx);
    cx.simulate_keystrokes("tab tab tab tab tab");
    press_enter(cx);
    assert!(!has_dialog::<UpdateDialog>(&workspace, cx));
    assert!(!work.join("c.txt").exists());

    open_update(cx);
    cx.simulate_keystrokes("tab tab tab tab tab tab");
    press_enter(cx);
    wait_for(cx, "the update", |_| work.join("c.txt").exists());
    wait_until_idle(&actions, cx);
}
