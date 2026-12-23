//! Real repositories in temporary folders, and a window with a project on one of them.

use crate::{
    ConflictsDialog,
    merge_window::{self, MergeWindow},
};
use fs::RealFs;
use git::feather_operations::GitOperation;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, WindowHandle};
use menu::Confirm;
use project::{Project, git_store::Repository};
use settings::{KeybindSource, KeymapFile};
use std::{path::Path, time::Duration};
use workspace::{AppState, MultiWorkspace, Workspace};

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const POLL_COUNT: usize = 1500;

#[allow(clippy::disallowed_methods)]
fn git_output(root: &Path, arguments: &[&str]) -> std::process::Output {
    std::process::Command::new("git")
        .args(arguments)
        .current_dir(root)
        .env("GIT_EDITOR", ":")
        .output()
        .unwrap()
}

#[track_caller]
pub fn run_git(root: &Path, arguments: &[&str]) -> String {
    let output = git_output(root, arguments);
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string()
}

#[track_caller]
pub fn run_into_conflict(root: &Path, arguments: &[&str]) {
    let output = git_output(root, arguments);
    assert!(
        !output.status.success(),
        "git {arguments:?} had no conflict"
    );
}

#[track_caller]
pub fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[track_caller]
pub fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

pub fn commit_all(root: &Path, message: &str) {
    run_git(root, &["add", "--all"]);
    run_git(root, &["commit", "--quiet", "-m", message]);
}

fn repository() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    run_git(root, &["init", "--quiet", "-b", "main"]);
    for (name, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgSign", "false"),
        ("core.autocrlf", "false"),
        ("core.fileMode", "false"),
    ] {
        run_git(root, &["config", name, value]);
    }
    directory
}

/// A repository on `main` with a branch `topic`. Each file has the versions of the ancestor, of
/// `main` and of `topic`; `None` is a file that is not there.
pub fn diverged(files: &[(&str, [Option<&str>; 3])]) -> tempfile::TempDir {
    let directory = repository();
    let root = directory.path();
    write(root, "readme.md", "This file has no conflict.\n");
    let put = |version: usize| {
        for (path, versions) in files {
            match versions[version] {
                Some(content) => write(root, path, content),
                None if root.join(path).exists() => {
                    std::fs::remove_file(root.join(path)).unwrap();
                }
                None => {}
            }
        }
    };
    put(0);
    commit_all(root, "Start");
    run_git(root, &["checkout", "--quiet", "-b", "topic"]);
    put(2);
    commit_all(root, "Change on topic");
    run_git(root, &["checkout", "--quiet", "main"]);
    put(1);
    commit_all(root, "Change on main");
    directory
}

pub fn init_test(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        AppState::test(cx);
        editor::init(cx);
        crate::init(cx);
        cx.bind_keys(
            KeymapFile::load_asset(
                "keymaps/feather/merge.json",
                Some(KeybindSource::Default),
                cx,
            )
            .expect("every binding of the merge window loads"),
        );
    });
}

pub async fn open_workspace<'a>(
    root: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let project = Project::test(RealFs::new(None, cx.executor()), [root], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    (workspace, cx)
}

/// Git, the disk and the file watcher answer in real time.
#[track_caller]
pub fn wait_for<R>(
    cx: &mut VisualTestContext,
    what: &str,
    mut find: impl FnMut(&mut VisualTestContext) -> Option<R>,
) -> R {
    for _ in 0..POLL_COUNT {
        cx.run_until_parked();
        if let Some(found) = find(cx) {
            return found;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    panic!("waited too long for {what}");
}

#[track_caller]
pub fn active_repository(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<Repository> {
    wait_for(cx, "the repository", |cx| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.project().read(cx).active_repository(cx)
        })
    })
}

/// Runs an operation the way the menus do.
#[track_caller]
pub fn start(workspace: &Entity<Workspace>, operation: GitOperation, cx: &mut VisualTestContext) {
    let repository = active_repository(workspace, cx);
    repository
        .update(cx, |repository, cx| {
            repository.run_git_operation(operation, cx)
        })
        .detach();
}

pub fn dialog(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<ConflictsDialog>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<ConflictsDialog>(cx)
    })
}

/// Opens the dialog by its action.
#[track_caller]
pub fn show_dialog(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<ConflictsDialog> {
    active_repository(workspace, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        ConflictsDialog::show(workspace, window, cx);
    });
    wait_for(cx, "the Conflicts dialog", |cx| dialog(workspace, cx))
}

/// Presses "Merge…" for the selected file.
#[track_caller]
pub fn open_merge_window(
    dialog: &Entity<ConflictsDialog>,
    cx: &mut VisualTestContext,
) -> WindowHandle<MergeWindow> {
    dialog.update_in(cx, |dialog, window, cx| dialog.merge(&Confirm, window, cx));
    wait_for(cx, "the merge window", |cx| {
        cx.update(|_, cx| merge_window::windows(cx)).pop()
    })
}

#[track_caller]
pub fn wait_until_closed(cx: &mut VisualTestContext) {
    wait_for(cx, "the end of the merge window", |cx| {
        cx.update(|_, cx| merge_window::windows(cx))
            .is_empty()
            .then_some(())
    });
}
