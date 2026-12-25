//! The dialogs that edit commits, against real repositories: a cancelled dialog changes nothing,
//! what was not committed stays, and every edit can be taken back.

use super::*;
use crate::{
    feather_git_window::{GitWindow, git_actions},
    feather_remotes::{ManageRemotes, RemotesDialog, RemoveRemote},
    git_graph::GitGraph,
};
use ::fs::RealFs;
use gpui::{Bounds, TestAppContext, UpdateGlobal as _, VisualTestContext, point, size};
use pretty_assertions::assert_eq;
use project::trusted_worktrees::{self, DbTrustedPaths, PathTrust, TrustedWorktrees};
use settings::{DEFAULT_KEYMAP_PATH, KeybindSource, KeymapFile, SettingsStore};
use std::{fs, path::Path};
use workspace::{AppState, MultiWorkspace, Workspace};

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const POLL_COUNT: usize = 1500;

#[track_caller]
#[allow(clippy::disallowed_methods)]
pub(crate) fn git(directory: &Path, arguments: &[&str]) -> String {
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

#[track_caller]
pub(crate) fn write(root: &Path, path: &str, content: &str) {
    fs::write(root.join(path), content).unwrap();
}

#[track_caller]
pub(crate) fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

#[track_caller]
pub(crate) fn commit(root: &Path, message: &str) {
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", message]);
}

/// A repository with one commit for each file, of which a remote branch has the first.
pub(crate) fn repository_with(files: &[(&str, &str, &str)]) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    git(root, &["init", "--quiet", "-b", "main"]);
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(root, &["config", key, value]);
    }
    for (index, (path, content, message)) in files.iter().enumerate() {
        write(root, path, content);
        commit(root, message);
        if index == 0 {
            git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        }
    }
    directory
}

pub(crate) const COMMITS: [(&str, &str, &str); 4] = [
    ("base.txt", "base\n", "base"),
    ("one.txt", "one\n", "one"),
    ("two.txt", "two\n", "two"),
    ("three.txt", "three\n", "three"),
];

/// A window of 1024 by 768 pixels at a zoom of 200 percent.
pub(crate) fn small_window_at_a_large_zoom(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| settings.theme.ide_zoom = Some(200));
        });
    });
    cx.simulate_resize(size(px(1024.), px(768.)));
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.rem_size()) >= px(28.));
}

#[track_caller]
pub(crate) fn assert_in_window(selector: &'static str, cx: &mut VisualTestContext) {
    let window = Bounds::new(point(px(0.), px(0.)), size(px(1024.), px(768.)));
    let bounds = cx.debug_bounds(selector).expect(selector);
    assert!(
        bounds.left() >= window.left()
            && bounds.top() >= window.top()
            && bounds.right() <= window.right()
            && bounds.bottom() <= window.bottom(),
        "{selector} is at {bounds:?}"
    );
}

pub(crate) fn subjects(root: &Path) -> Vec<String> {
    git(root, &["log", "--format=%s"])
        .lines()
        .map(str::to_string)
        .collect()
}

/// Git, the disk and the file watcher answer in real time.
#[track_caller]
pub(crate) fn wait_for(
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

/// For the end of a test. A Git process that outlives the test wakes a task on the thread of the
/// system that saw it end, and that aborts the whole test program without a word.
pub(crate) fn let_git_end(cx: &mut VisualTestContext) {
    const QUIET_POLLS: usize = 50;

    for _ in 0..QUIET_POLLS {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(100));
        std::thread::sleep(POLL_INTERVAL);
    }
    cx.run_until_parked();
}

pub(crate) struct OpenProject {
    pub project: Entity<Project>,
    pub workspace: Entity<Workspace>,
}

impl OpenProject {
    pub(crate) fn repository(&self, cx: &mut VisualTestContext) -> Entity<Repository> {
        self.project
            .read_with(cx, |project, cx| project.active_repository(cx).unwrap())
    }

    pub(crate) fn actions(&self, cx: &mut VisualTestContext) -> Entity<GitActions> {
        self.workspace
            .read_with(cx, |workspace, cx| git_actions(workspace, cx).unwrap())
    }

    pub(crate) fn act(
        &self,
        cx: &mut VisualTestContext,
        act: impl FnOnce(&mut GitActions, Entity<Repository>, &mut Window, &mut Context<GitActions>),
    ) {
        let repository = self.repository(cx);
        self.actions(cx).update_in(cx, |actions, window, cx| {
            act(actions, repository, window, cx);
        });
    }

    pub(crate) fn modal<V: ModalView>(&self, cx: &mut VisualTestContext) -> Option<Entity<V>> {
        self.workspace
            .read_with(cx, |workspace, cx| workspace.active_modal::<V>(cx))
    }

    #[track_caller]
    pub(crate) fn wait_for_modal<V: ModalView>(&self, cx: &mut VisualTestContext) -> Entity<V> {
        wait_for(cx, "the dialog", |cx| self.modal::<V>(cx).is_some());
        self.modal::<V>(cx).unwrap()
    }

    #[track_caller]
    pub(crate) fn wait_until_idle(&self, cx: &mut VisualTestContext) {
        let actions = self.actions(cx);
        wait_for(cx, "the Git operation", |cx| {
            actions.read_with(cx, |actions, _| actions.running().is_none())
        });
    }
}

pub(crate) async fn open<'a>(
    root: &Path,
    cx: &'a mut TestAppContext,
) -> (OpenProject, &'a mut VisualTestContext) {
    open_folders(&[root], cx).await
}

pub(crate) async fn open_folders<'a>(
    roots: &[&Path],
    cx: &'a mut TestAppContext,
) -> (OpenProject, &'a mut VisualTestContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        trusted_worktrees::init(DbTrustedPaths::default(), cx);
        workspace::init(app_state, cx);
        language_model::init(cx);
        editor::init(cx);
        crate::init(cx);
        // Enter, for example, has its meaning from there.
        cx.bind_keys(
            KeymapFile::load_asset_allow_partial_failure(DEFAULT_KEYMAP_PATH, cx)
                .expect("the default keys load"),
        );
        cx.bind_keys(
            KeymapFile::load_asset(
                "keymaps/feather/git_history.json",
                Some(KeybindSource::Default),
                cx,
            )
            .expect("every key of the dialogs loads"),
        );
    });
    let project = Project::test_with_worktree_trust(
        RealFs::new(None, cx.executor()),
        roots.iter().copied(),
        cx,
    )
    .await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    // Feather changes commits only where the user trusts the project.
    cx.update(|cx| {
        let worktree_store = project.read(cx).worktree_store();
        let paths = worktree_store
            .read(cx)
            .worktrees()
            .map(|worktree| PathTrust::Worktree(worktree.read(cx).id()))
            .collect();
        let trusted_worktrees = TrustedWorktrees::try_get_global(cx).unwrap();
        trusted_worktrees.update(cx, |trusted_worktrees, cx| {
            trusted_worktrees.trust(&worktree_store, paths, cx);
        });
    });
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    workspace.update_in(cx, |workspace, window, cx| {
        let git_window = cx.new(|cx| GitWindow::new(workspace, window, cx));
        workspace.add_panel(git_window, window, cx);
    });
    wait_for(cx, "the trusted branch", |cx| {
        project.read_with(cx, |project, cx| {
            project.active_repository(cx).is_some_and(|repository| {
                let repository = repository.read(cx);
                repository.branch.is_some() && repository.is_trusted()
            })
        })
    });
    (OpenProject { project, workspace }, cx)
}

#[track_caller]
fn oid(root: &Path, revision: &str) -> Oid {
    git(root, &["rev-parse", revision]).parse().unwrap()
}

#[gpui::test]
async fn test_a_new_message_can_be_cancelled_and_taken_back(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    let old_head = git(root, &["rev-parse", "HEAD"]);
    write(root, "one.txt", "one\nunsaved\n");
    let (project, cx) = open(root, cx).await;
    let commit = oid(root, "HEAD~2");

    let ask = |project: &OpenProject, cx: &mut VisualTestContext| {
        project.act(cx, |actions, repository, window, cx| {
            actions.edit_commit_message(commit, repository, window, cx);
        });
        project.wait_for_modal::<CommitMessageModal>(cx)
    };
    let modal = ask(&project, cx);
    let text = modal.read_with(cx, |modal, cx| modal.editor().read(cx).text(cx));
    assert_eq!(text, "one");
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert!(project.modal::<CommitMessageModal>(cx).is_none());
    assert_eq!(git(root, &["rev-parse", "HEAD"]), old_head);

    // An empty message is refused, and the dialog stays.
    let modal = ask(&project, cx);
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    editor.update_in(cx, |editor, window, cx| editor.set_text("", window, cx));
    cx.simulate_keystrokes("ctrl-enter");
    assert!(modal.read_with(cx, |modal, _| modal.error().is_some()));
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("uno", window, cx);
    });
    cx.simulate_keystrokes("ctrl-enter");
    wait_for(cx, "the new message", |_| {
        subjects(root) == ["three", "two", "uno", "base"]
    });
    project.wait_until_idle(cx);
    assert_eq!(read(root, "one.txt"), "one\nunsaved\n");

    cx.dispatch_action(zed_actions::toast::RunAction);
    wait_for(cx, "the way back", |_| {
        git(root, &["rev-parse", "HEAD"]) == old_head
    });
    project.wait_until_idle(cx);
    assert_eq!(read(root, "one.txt"), "one\nunsaved\n");
}

#[gpui::test]
async fn test_commits_are_only_dropped_after_a_question(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    let (project, cx) = open(root, cx).await;
    let commit = oid(root, "HEAD~1");
    let drop_commit = |project: &OpenProject, cx: &mut VisualTestContext| {
        project.act(cx, |actions, repository, window, cx| {
            actions.drop_commits(vec![commit], repository, window, cx);
        });
        wait_for(cx, "the question", |cx| cx.has_pending_prompt());
    };
    drop_commit(&project, cx);
    let (title, detail) = cx.pending_prompt().unwrap();
    assert_eq!(title, "Drop 1 commit from main?");
    assert!(detail.contains("two"), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    project.wait_until_idle(cx);
    assert_eq!(subjects(root), ["three", "two", "one", "base"]);

    drop_commit(&project, cx);
    cx.simulate_prompt_answer("Drop");
    wait_for(cx, "the shorter branch", |_| {
        subjects(root) == ["three", "one", "base"]
    });
    assert!(!root.join("two.txt").exists());
}

#[gpui::test]
async fn test_a_pushed_commit_is_refused_with_a_reason(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    let (project, cx) = open(root, cx).await;
    let commit = oid(root, "HEAD~3");
    project.act(cx, |actions, repository, window, cx| {
        actions.edit_commit_message(commit, repository, window, cx);
    });
    wait_for(cx, "the reason", |cx| cx.has_pending_prompt());
    let (_, detail) = cx.pending_prompt().unwrap();
    assert!(detail.contains("no remote branch has"), "{detail}");
    cx.simulate_prompt_answer("OK");
    cx.run_until_parked();
    assert!(project.modal::<CommitMessageModal>(cx).is_none());
}

#[gpui::test]
async fn test_a_drop_that_conflicts_waits_and_ends_with_a_way_back(cx: &mut TestAppContext) {
    let directory = repository_with(&[
        ("a.txt", "base\n", "base"),
        ("a.txt", "one\n", "one"),
        ("a.txt", "two\n", "two"),
    ]);
    let root = directory.path();
    let old_head = git(root, &["rev-parse", "HEAD"]);
    let (project, cx) = open(root, cx).await;
    let commit = oid(root, "HEAD~1");
    project.act(cx, |actions, repository, window, cx| {
        let history = actions.history.clone();
        let repository_id = repository.read(cx).id;
        history.update(cx, |history, cx| history.watch(repository_id, cx));
        actions.drop_commits(vec![commit], repository, window, cx);
    });
    wait_for(cx, "the question", |cx| cx.has_pending_prompt());
    cx.simulate_prompt_answer("Drop");
    let actions = project.actions(cx);
    wait_for(cx, "the conflict", |cx| {
        actions.read_with(cx, |actions, _| {
            actions
                .stopped_operation()
                .is_some_and(|stopped| stopped.conflicted_files == ["a.txt"])
        })
    });

    write(root, "a.txt", "solved\n");
    git(root, &["add", "a.txt"]);
    git(root, &["-c", "core.editor=:", "rebase", "--continue"]);
    wait_for(cx, "the offer to take it back", |cx| {
        project.repository(cx).update(cx, |repository, cx| {
            repository.rescan(cx);
        });
        cx.dispatch_action(zed_actions::toast::RunAction);
        cx.run_until_parked();
        git(root, &["rev-parse", "HEAD"]) == old_head
    });
    assert_eq!(read(root, "a.txt"), "two\n");
}

#[gpui::test]
async fn test_some_files_are_extracted_with_the_keyboard(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS[..1]);
    let root = directory.path();
    write(root, "one.txt", "one\n");
    write(root, "two.txt", "two\n");
    commit(root, "both");
    let (project, cx) = open(root, cx).await;
    let commit = oid(root, "HEAD");
    project.act(cx, |actions, repository, window, cx| {
        actions.extract_changes(commit, repository, window, cx);
    });
    let modal = project.wait_for_modal::<CommitMessageModal>(cx);
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("only two", window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-enter");
    assert!(modal.read_with(cx, |modal, _| modal.error().is_some()));
    cx.simulate_keystrokes("tab");
    modal.update_in(cx, |modal, window, _| {
        assert!(modal.list_focus_handle.is_focused(window));
    });
    cx.simulate_keystrokes("down space");
    modal.read_with(cx, |modal, _| {
        let chosen: Vec<bool> = modal
            .files
            .iter()
            .map(|(_, is_chosen)| *is_chosen)
            .collect();
        assert_eq!(chosen, [false, true]);
    });
    modal.update_in(cx, |modal, window, cx| {
        modal.confirm(&Confirm, window, cx);
        assert_eq!(modal.error(), None);
    });
    project.wait_until_idle(cx);
    assert_eq!(subjects(root), ["only two", "both", "base"]);
    assert_eq!(
        git(root, &["show", "--format=", "--name-only", "HEAD"]),
        "two.txt"
    );
}

#[gpui::test]
async fn test_undoing_a_commit_keeps_its_files(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    let (project, cx) = open(root, cx).await;
    let commit = oid(root, "HEAD");
    project.act(cx, |actions, repository, window, cx| {
        actions.undo_commit(commit, repository, window, cx);
    });
    project.wait_for_modal::<FieldsModal>(cx);
    cx.dispatch_action(menu::Confirm);
    wait_for(cx, "the shorter branch", |_| {
        subjects(root) == ["two", "one", "base"]
    });
    assert_eq!(read(root, "three.txt"), "three\n");
}

/// The entry of the log's menu with this label, and why it cannot be used.
fn refusal_in_menu(
    commits: Vec<Oid>,
    project: &OpenProject,
    cx: &mut VisualTestContext,
) -> (Option<SharedString>, Option<SharedString>) {
    let actions = project.actions(cx);
    let repository = project.repository(cx);
    cx.update(|_, cx| {
        let entries = HistoryEntries::new(commits, &actions, &repository, cx);
        (entries.refusal, entries.undo_refusal)
    })
}

#[gpui::test]
async fn test_the_menu_knows_which_commits_can_be_edited(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    let (project, cx) = open(root, cx).await;
    let repository = project.repository(cx);
    let actions = project.actions(cx);
    let history = actions.read_with(cx, |actions, _| actions.history.clone());
    let repository_id = repository.read_with(cx, |repository, _| repository.id);
    history.update(cx, |history, cx| history.watch(repository_id, cx));
    wait_for(cx, "the commits", |cx| {
        history.read_with(cx, |history, _| history.head(repository_id).is_some())
    });

    assert_eq!(
        refusal_in_menu(vec![oid(root, "HEAD")], &project, cx),
        (None, None)
    );
    let (refusal, undo_refusal) = refusal_in_menu(vec![oid(root, "HEAD~1")], &project, cx);
    assert_eq!(refusal, None);
    assert!(undo_refusal.unwrap().contains("not the last"));
    let (refusal, _) = refusal_in_menu(vec![oid(root, "HEAD"), oid(root, "HEAD~3")], &project, cx);
    assert!(refusal.unwrap().contains("no remote branch has"));
}

#[gpui::test]
async fn test_the_log_goes_to_a_tag(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    git(root, &["tag", "v1", "HEAD~1"]);
    let tagged = oid(root, "v1");
    let (project, cx) = open(root, cx).await;
    let git_window = project.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<GitWindow>(window, cx).unwrap()
    });
    cx.run_until_parked();
    git_window.update_in(cx, |git_window, window, cx| {
        git_window.go_to_reference("v1".into(), window, cx);
    });
    let graph: Entity<GitGraph> = git_window.read_with(cx, |window, _| window.graph_for_test());
    wait_for(cx, "the commit of the tag", |cx| {
        graph.read_with(cx, |graph, _| graph.selected_commits_for_test()) == [tagged]
    });

    git_window.update_in(cx, |git_window, window, cx| {
        git_window.go_to_reference("nowhere".into(), window, cx);
    });
    wait_for(cx, "the explanation", |cx| cx.has_pending_prompt());
    let (_, detail) = cx.pending_prompt().unwrap();
    assert!(detail.contains("nowhere"), "{detail}");
}

#[gpui::test]
async fn test_a_new_commit_is_put_into_its_target(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    write(root, "one.txt", "one\nfixed\n");
    commit(root, "fixup! one");
    write(root, "two.txt", "two\nunsaved\n");
    let old_head = git(root, &["rev-parse", "HEAD"]);
    let (project, cx) = open(root, cx).await;
    let put = |target: &str, cx: &mut VisualTestContext| {
        let target = git(root, &["rev-parse", target]);
        let commit = git(root, &["rev-parse", "HEAD"]);
        let repository = project.repository(cx);
        project.workspace.update_in(cx, |workspace, window, cx| {
            rebase_into_target(workspace, repository, target, commit, window, cx);
        });
    };

    // A commit that a remote branch has stays as it is, and so does the new one.
    put("HEAD~4", cx);
    wait_for(cx, "the reason", |cx| cx.has_pending_prompt());
    let (title, _) = cx.pending_prompt().unwrap();
    assert_eq!(title, "The commit is made, but not rebased");
    cx.simulate_prompt_answer("OK");
    project.wait_until_idle(cx);
    assert_eq!(git(root, &["rev-parse", "HEAD"]), old_head);

    put("HEAD~3", cx);
    wait_for(cx, "the rebased branch", |_| {
        subjects(root) == ["three", "two", "one", "base"]
    });
    project.wait_until_idle(cx);
    assert_eq!(git(root, &["show", "HEAD~2:one.txt"]), "one\nfixed");
    assert_eq!(read(root, "two.txt"), "two\nunsaved\n");

    cx.dispatch_action(zed_actions::toast::RunAction);
    wait_for(cx, "the way back", |_| {
        git(root, &["rev-parse", "HEAD"]) == old_head
    });
    project.wait_until_idle(cx);
    assert_eq!(read(root, "two.txt"), "two\nunsaved\n");
}

#[gpui::test]
async fn test_remotes_are_listed_and_only_removed_after_a_question(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    let url = "https://example.com/project.git";
    git(root, &["remote", "add", "origin", url]);
    let (project, cx) = open(root, cx).await;
    let open_dialog = |cx: &mut VisualTestContext| {
        cx.dispatch_action(ManageRemotes);
        project.wait_for_modal::<RemotesDialog>(cx)
    };
    let dialog = open_dialog(cx);
    let names = dialog.read_with(cx, |dialog, _| dialog.names());
    assert_eq!(names, [format!("origin {url}")]);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.remove(&RemoveRemote, window, cx);
    });
    wait_for(cx, "the question", |cx| cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    project.wait_until_idle(cx);
    assert_eq!(git(root, &["remote"]), "origin");

    // The list comes back by itself after a change.
    let dialog = project.wait_for_modal::<RemotesDialog>(cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.edit(&Confirm, window, cx);
    });
    let form = project.wait_for_modal::<FieldsModal>(cx);
    let name = form.read_with(cx, |form, _| form.field(0).clone());
    name.update_in(cx, |editor, window, cx| {
        editor.set_text("upstream", window, cx);
    });
    cx.dispatch_action(Confirm);
    wait_for(cx, "the new name", |_| git(root, &["remote"]) == "upstream");
    project.wait_until_idle(cx);
    let dialog = project.wait_for_modal::<RemotesDialog>(cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.remove(&RemoveRemote, window, cx);
    });
    wait_for(cx, "the question", |cx| cx.has_pending_prompt());
    cx.simulate_prompt_answer("Remove");
    wait_for(cx, "the end of the remote", |_| {
        git(root, &["remote"]).is_empty()
    });
}

#[gpui::test]
async fn test_a_side_window_puts_a_new_commit_into_its_target(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS);
    let root = directory.path();
    write(root, "one.txt", "one\nfixed\n");
    commit(root, "fixup! one");
    let (project, cx) = open(root, cx).await;
    let main_window = cx
        .update(|window, _| window.window_handle())
        .downcast::<MultiWorkspace>()
        .unwrap();
    let (side_window, side) = workspace::feather_side_windows::open_for_test(main_window, cx);
    let target = git(root, &["rev-parse", "HEAD~3"]);
    let commit = git(root, &["rev-parse", "HEAD"]);
    let repository = project.repository(cx);
    let side_cx = &mut VisualTestContext::from_window(side_window.into(), cx);
    side.update_in(side_cx, |side, window, cx| {
        rebase_into_target(side, repository, target, commit, window, cx);
    });
    wait_for(cx, "the rebased branch", |_| {
        subjects(root) == ["three", "two", "one", "base"]
    });
    project.wait_until_idle(cx);
    assert_eq!(git(root, &["show", "HEAD~2:one.txt"]), "one\nfixed");
    let_git_end(cx);
}

#[gpui::test]
async fn test_the_message_dialog_fits_a_small_window(cx: &mut TestAppContext) {
    let directory = repository_with(&COMMITS[..1]);
    let root = directory.path();
    for number in 0..20 {
        write(root, &format!("file{number}.txt"), "text\n");
    }
    commit(root, "many files");
    let (project, cx) = open(root, cx).await;
    let commit = oid(root, "HEAD");
    project.act(cx, |actions, repository, window, cx| {
        actions.extract_changes(commit, repository, window, cx);
    });
    project.wait_for_modal::<CommitMessageModal>(cx);
    small_window_at_a_large_zoom(cx);
    assert_in_window("message-title", cx);
    assert_in_window("message-buttons", cx);
    let_git_end(cx);
}
