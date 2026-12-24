use super::*;
use fs::RealFs;
use git_ui::git_panel::GitPanel;
use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
use pretty_assertions::assert_eq;
use settings::{KeybindSource, KeymapFile, SettingsStore};
use std::fs as std_fs;
use workspace::{AppState, MultiWorkspace};

mod history;
mod own_window;
mod selection;
mod update_shelf;

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const POLL_COUNT: usize = 1500;

#[allow(clippy::disallowed_methods)]
#[track_caller]
pub(crate) fn run_git(directory: &Path, arguments: &[&str]) -> String {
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

pub(crate) fn repository_with(files: &[(&str, &str)]) -> tempfile::TempDir {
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
    std_fs::write(root.join(".git/info/exclude"), ".idea/\n").unwrap();
    for (path, content) in files {
        write(root, path, content);
    }
    run_git(root, &["add", "--all"]);
    run_git(root, &["commit", "--quiet", "-m", "base"]);
    directory
}

#[track_caller]
pub(crate) fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    std_fs::create_dir_all(path.parent().unwrap()).unwrap();
    std_fs::write(path, content).unwrap();
}

#[track_caller]
pub(crate) fn read(root: &Path, path: &str) -> String {
    std_fs::read_to_string(root.join(path)).unwrap()
}

pub(crate) fn numbered_lines(count: usize) -> String {
    (1..=count)
        .map(|number| format!("line {number}\n"))
        .collect()
}

pub(crate) fn init_test(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        AppState::test(cx);
        editor::init(cx);
        language_model::init(cx);
        crate::init(cx);
        git_ui::init(cx);
        cx.bind_keys(
            KeymapFile::load_asset(
                "keymaps/feather/commit_window.json",
                Some(KeybindSource::Default),
                cx,
            )
            .expect("every binding of the Commit window loads"),
        );
    });
}

pub(crate) async fn open_panel<'a>(
    root: &Path,
    cx: &'a mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<CommitPanel>,
    &'a mut VisualTestContext,
) {
    let project = Project::test(RealFs::new(None, cx.executor()), [root], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = CommitPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        workspace.open_panel::<CommitPanel>(window, cx);
        panel
    });
    (workspace, panel, cx)
}

/// Git, the disk and the file watcher answer in real time.
#[track_caller]
pub(crate) fn wait_for(
    panel: &Entity<CommitPanel>,
    cx: &mut VisualTestContext,
    what: &str,
    is_done: impl Fn(&CommitPanel, &App) -> bool,
) {
    for _ in 0..POLL_COUNT {
        cx.run_until_parked();
        if panel.read_with(cx, |panel, cx| is_done(panel, cx)) {
            return;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    let state = panel.read_with(cx, |panel, _| {
        format!("{:?}, {:?}", panel.rows, panel.notice)
    });
    panic!("waited too long for {what}: {state}");
}

pub(crate) fn file_names(panel: &CommitPanel) -> Vec<String> {
    panel
        .rows
        .iter()
        .filter_map(|row| match row {
            Row::File { path, .. } => path.rsplit('/').next().map(str::to_string),
            _ => None,
        })
        .collect()
}

#[track_caller]
fn index_of_file(panel: &CommitPanel, name: &str) -> usize {
    panel
        .rows
        .iter()
        .position(|row| matches!(row, Row::File { path, .. } if path.ends_with(name)))
        .unwrap()
}

#[track_caller]
fn tick_file(panel: &Entity<CommitPanel>, name: &str, cx: &mut VisualTestContext) {
    panel.update(cx, |panel, cx| {
        let index = index_of_file(panel, name);
        panel.toggle_row(index, cx);
        assert_eq!(
            panel.tick_of(&panel.rows[index].clone(), cx),
            Some(ToggleState::Selected)
        );
    });
}

fn hunk_rows(panel: &CommitPanel) -> Vec<usize> {
    panel
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| matches!(row, Row::Hunk { .. }))
        .map(|(index, _)| index)
        .collect()
}

fn expand_file(panel: &Entity<CommitPanel>, name: &str, count: usize, cx: &mut VisualTestContext) {
    panel.update(cx, |panel, cx| {
        let index = index_of_file(panel, name);
        panel.set_open(index, true, cx);
    });
    wait_for(panel, cx, "the changed lines", |panel, _| {
        hunk_rows(panel).len() == count
    });
}

fn commit(panel: &Entity<CommitPanel>, message: &str, cx: &mut VisualTestContext) -> Notice {
    panel.update_in(cx, |panel, window, cx| {
        panel.set_message(message, window, cx);
        panel.commit(&Commit, window, cx);
    });
    wait_for(panel, cx, "the commit", |panel, _| {
        panel.busy.is_none() && panel.notice.is_some()
    });
    panel.update(cx, |panel, _| panel.notice.take().unwrap())
}

#[gpui::test]
async fn ticked_files_and_lines_are_committed(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("whole.txt", "one\n"), ("lines.txt", &numbered_lines(20))]);
    let root = directory.path();
    write(root, "whole.txt", "two\n");
    write(
        root,
        "lines.txt",
        &numbered_lines(20)
            .replace("line 2\n", "changed 2\n")
            .replace("line 12\n", "changed 12\n"),
    );
    write(root, "new.txt", "new\n");
    write(root, "staged.txt", "staged\n");
    run_git(root, &["add", "staged.txt"]);
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["lines.txt", "staged.txt", "whole.txt", "new.txt"]
    });
    panel.read_with(cx, |panel, cx| {
        assert!(panel.rows.contains(&Row::Group(UNVERSIONED)));
        assert!(!panel.changes.read(cx).has_ticks());
    });

    let notice = commit(&panel, "Too early", cx);
    assert!(notice.is_error);
    assert!(notice.text.contains("Tick"), "{}", notice.text);

    tick_file(&panel, "whole.txt", cx);
    tick_file(&panel, "new.txt", cx);
    expand_file(&panel, "lines.txt", 2, cx);
    panel.update(cx, |panel, cx| {
        let second_hunk = hunk_rows(panel)[1];
        panel.toggle_row(second_hunk, cx);
        let file = panel.rows[index_of_file(panel, "lines.txt")].clone();
        assert_eq!(panel.tick_of(&file, cx), Some(ToggleState::Indeterminate));
        let list = panel.rows[0].clone();
        assert_eq!(panel.tick_of(&list, cx), Some(ToggleState::Indeterminate));
    });

    let empty = commit(&panel, "  ", cx);
    assert!(empty.is_error);
    let notice = commit(&panel, "Some changes", cx);
    assert!(!notice.is_error, "{notice:?}");

    assert_eq!(
        run_git(root, &["show", "--format=%s", "--name-status", "HEAD"]),
        "Some changes\n\nM\tlines.txt\nA\tnew.txt\nM\twhole.txt"
    );
    assert_eq!(
        run_git(root, &["show", "HEAD:lines.txt"]),
        numbered_lines(20)
            .replace("line 12\n", "changed 12\n")
            .trim_end()
    );
    assert_eq!(
        run_git(root, &["status", "--porcelain"]),
        " M lines.txt\nA  staged.txt"
    );
    wait_for(&panel, cx, "the rest", |panel, _| {
        file_names(panel) == ["lines.txt", "staged.txt"] && hunk_rows(panel).len() == 1
    });
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.message(cx), "");
        assert_eq!(panel.messages.history(), ["Some changes"]);
        assert!(!panel.changes.read(cx).has_ticks());
    });
}

#[gpui::test]
async fn amending_shows_the_last_message_and_its_files(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("base.txt", "one\n")]);
    let root = directory.path();
    write(root, "base.txt", "two\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, cx| {
        file_names(panel) == ["base.txt"]
            && panel
                .project
                .read(cx)
                .active_repository(cx)
                .is_some_and(|repository| repository.read(cx).head_commit.is_some())
    });

    panel.update_in(cx, |panel, window, cx| {
        panel.set_message("draft", window, cx);
        panel.toggle_amend(&ToggleAmend, window, cx);
        assert_eq!(panel.message(cx), "base");
    });
    wait_for(&panel, cx, "the last commit", |panel, _| {
        panel.rows.ends_with(&[
            Row::Group(LAST_COMMIT),
            Row::CommittedFile('A', RepoPath::new("base.txt").unwrap()),
        ])
    });
    panel.update_in(cx, |panel, window, cx| {
        panel.toggle_amend(&ToggleAmend, window, cx);
        assert_eq!(panel.message(cx), "draft");
        assert!(!panel.is_amending());
        panel.toggle_amend(&ToggleAmend, window, cx);
    });

    // Without a tick, only the message changes.
    let notice = commit(&panel, "better", cx);
    assert!(!notice.is_error, "{notice:?}");
    assert_eq!(run_git(root, &["log", "--format=%s"]), "better");
    assert_eq!(run_git(root, &["status", "--porcelain"]), " M base.txt");
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.message(cx), "draft");
        assert!(!panel.is_amending());
    });
}

#[gpui::test]
async fn lines_of_one_file_go_to_two_changelists(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("lines.txt", &numbered_lines(20))]);
    let root = directory.path();
    let changed = numbered_lines(20)
        .replace("line 2\n", "changed 2\n")
        .replace("line 12\n", "changed 12\n");
    write(root, "lines.txt", &changed);
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["lines.txt"]
    });

    let created = panel.update(cx, |panel, cx| {
        panel
            .changes
            .update(cx, |changes, cx| changes.create_list("Later".into(), cx))
    });
    created.await.unwrap();
    expand_file(&panel, "lines.txt", 2, cx);
    let later = panel.update(cx, |panel, cx| {
        let later = panel
            .changes
            .read(cx)
            .lists()
            .lists()
            .iter()
            .find(|list| list.name == "Later")
            .unwrap()
            .id
            .clone();
        panel.selected = Some(hunk_rows(panel)[1]);
        panel.move_selected(later.clone(), cx);
        later
    });
    wait_for(&panel, cx, "the move", |panel, _| {
        panel.busy.is_none() && file_names(panel) == ["lines.txt", "lines.txt"]
    });
    let workspace_file = read(root, ".idea/workspace.xml");
    assert!(workspace_file.contains("name=\"Later\""));
    assert!(workspace_file.contains(&format!(
        "start1=\"11\" end1=\"12\" start2=\"11\" end2=\"12\" changelist=\"{later}\""
    )));

    // The tick of the file in the first list takes only the lines of that list.
    tick_file(&panel, "lines.txt", cx);
    let notice = commit(&panel, "First list", cx);
    assert!(!notice.is_error, "{notice:?}");
    assert_eq!(
        run_git(root, &["show", "HEAD:lines.txt"]),
        numbered_lines(20)
            .replace("line 2\n", "changed 2\n")
            .trim_end()
    );
    wait_for(&panel, cx, "the rest", |panel, _| {
        file_names(panel) == ["lines.txt"]
            && panel
                .rows
                .iter()
                .any(|row| matches!(row, Row::File { list: Some(list), .. } if *list == later))
    });
    assert_eq!(read(root, "lines.txt"), changed);
}

#[gpui::test]
async fn moving_to_another_changelist_with_one_list_takes_the_files(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("first.txt", "a\n"), ("second.txt", "b\n")]);
    let root = directory.path();
    write(root, "first.txt", "changed\n");
    write(root, "second.txt", "changed\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["first.txt", "second.txt"]
    });

    panel.update_in(cx, |panel, window, cx| {
        panel.selected = Some(index_of_file(panel, "second.txt"));
        panel.move_to_changelist(&MoveToChangelist, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("Later");
    cx.dispatch_action(menu::Confirm);
    wait_for(&panel, cx, "the move", |panel, cx| {
        let lists = panel.changes.read(cx).lists();
        let Some(later) = lists.lists().iter().find(|list| list.name == "Later") else {
            return false;
        };
        let is_in_later = |name: &str| {
            panel.rows.iter().any(|row| {
                matches!(row, Row::File { list: Some(list), path }
                    if *list == later.id && path.ends_with(name))
            })
        };
        panel.busy.is_none() && is_in_later("second.txt") && !is_in_later("first.txt")
    });
}

#[gpui::test]
async fn shelved_changes_leave_and_come_back(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[
        ("changed.txt", "one\n"),
        ("deleted.txt", "gone\n"),
        ("lines.txt", &numbered_lines(20)),
        ("stays.txt", "one\n"),
    ]);
    let root = directory.path();
    let lines = numbered_lines(20)
        .replace("line 2\n", "changed 2\n")
        .replace("line 12\n", "changed 12\n");
    write(root, "changed.txt", "two\n");
    run_git(root, &["add", "changed.txt"]);
    std_fs::remove_file(root.join("deleted.txt")).unwrap();
    write(root, "lines.txt", &lines);
    write(root, "stays.txt", "two\n");
    write(root, "folder/new.txt", "new\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 5
    });
    for name in ["changed.txt", "deleted.txt", "new.txt"] {
        tick_file(&panel, name, cx);
    }
    expand_file(&panel, "lines.txt", 2, cx);
    panel.update(cx, |panel, cx| {
        let first_hunk = hunk_rows(panel)[0];
        panel.toggle_row(first_hunk, cx);
        panel.shelve_as("Work".into(), cx);
    });
    wait_for(&panel, cx, "the shelf", |panel, cx| {
        panel.busy.is_none() && panel.changes.read(cx).shelved().len() == 1
    });
    panel.read_with(cx, |panel, _| assert_eq!(panel.notice, None));
    assert_eq!(
        run_git(root, &["status", "--porcelain"]),
        " M lines.txt\n M stays.txt"
    );
    assert_eq!(read(root, "changed.txt"), "one\n");
    assert_eq!(read(root, "deleted.txt"), "gone\n");
    assert_eq!(
        read(root, "lines.txt"),
        numbered_lines(20).replace("line 12\n", "changed 12\n")
    );
    assert!(!root.join("folder/new.txt").exists());

    panel.update_in(cx, |panel, window, cx| {
        panel.set_tab(PanelTab::Shelf, cx);
        assert!(matches!(panel.rows.as_slice(), [Row::Shelved(_)]));
        panel.selected = Some(0);
        panel.unshelve_silently(&UnshelveSilently, window, cx);
    });
    wait_for(&panel, cx, "the changes from the shelf", |panel, cx| {
        panel.busy.is_none()
            && panel
                .changes
                .read(cx)
                .shelved()
                .iter()
                .all(|list| list.is_unshelved)
    });
    panel.read_with(cx, |panel, _| assert_eq!(panel.notice, None));
    assert_eq!(read(root, "changed.txt"), "two\n");
    assert_eq!(read(root, "lines.txt"), lines);
    assert_eq!(read(root, "folder/new.txt"), "new\n");
    assert!(!root.join("deleted.txt").exists());
}

#[gpui::test]
async fn shelved_changes_without_a_place_become_conflicts(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("fits.txt", "one\n"), ("moved.txt", "base\n")]);
    let root = directory.path();
    write(root, "fits.txt", "shelved\n");
    write(root, "moved.txt", "shelved\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 2
    });
    for name in ["fits.txt", "moved.txt"] {
        tick_file(&panel, name, cx);
    }
    panel.update(cx, |panel, cx| panel.shelve_as("Work".into(), cx));
    wait_for(&panel, cx, "the shelf", |panel, cx| {
        panel.busy.is_none() && panel.changes.read(cx).shelved().len() == 1
    });
    write(root, "moved.txt", "committed\n");
    run_git(root, &["commit", "--quiet", "-am", "later"]);

    panel.update_in(cx, |panel, window, cx| {
        panel.set_tab(PanelTab::Shelf, cx);
        panel.selected = Some(0);
        panel.unshelve_silently(&UnshelveSilently, window, cx);
    });
    wait_for(&panel, cx, "the conflict", |panel, cx| {
        panel.busy.is_none() && panel.changes.read(cx).conflicted().count() == 1
    });

    panel.update(cx, |panel, cx| {
        assert_eq!(panel.notice, None);
        assert!(!panel.changes.read(cx).shelved()[0].is_unshelved);
        panel.set_tab(PanelTab::Commit, cx);
        assert_eq!(panel.rows[0], Row::Group(CONFLICTS));
        assert!(matches!(&panel.rows[1], Row::File { path, .. } if path.ends_with("moved.txt")));
        assert_eq!(file_names(panel), ["moved.txt", "fits.txt"]);
    });
    assert_eq!(read(root, "fits.txt"), "shelved\n");
    assert_eq!(read(root, "moved.txt"), "committed\n");
    assert_eq!(run_git(root, &["show", ":1:moved.txt"]), "base");
    assert_eq!(run_git(root, &["show", ":2:moved.txt"]), "committed");
    assert_eq!(run_git(root, &["show", ":3:moved.txt"]), "shelved");
}

#[gpui::test]
async fn the_message_belongs_to_the_active_changelist(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n")]);
    let root = directory.path();
    write(
        root,
        ".idea/workspace.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="ChangeListManager">
    <list default="true" id="1" name="First" comment="from the other IDE" />
    <list id="2" name="Second" comment="" />
  </component>
</project>"#,
    );
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changelists", |panel, cx| {
        panel.message(cx) == "from the other IDE"
    });

    let set_active = |id: &str, cx: &mut VisualTestContext| {
        panel.update(cx, |panel, cx| {
            panel
                .changes
                .update(cx, |changes, cx| changes.set_active_list(id.into(), cx))
        })
    };
    set_active("2", cx).await.unwrap();
    wait_for(&panel, cx, "an empty message", |panel, cx| {
        panel.message(cx).is_empty()
    });
    panel.update_in(cx, |panel, window, cx| {
        panel.set_message("second", window, cx)
    });
    set_active("1", cx).await.unwrap();
    wait_for(&panel, cx, "the first message", |panel, cx| {
        panel.message(cx) == "from the other IDE"
    });
    set_active("2", cx).await.unwrap();
    wait_for(&panel, cx, "the second message", |panel, cx| {
        panel.message(cx) == "second"
    });
}

#[gpui::test]
async fn the_git_panel_can_be_switched_back_on(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n")]);
    let root = directory.path();
    write(root, "a.txt", "two\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    let git_panel = workspace.update_in(cx, |workspace, window, cx| {
        let git_panel = GitPanel::new_test(workspace, window, cx);
        workspace.add_panel(git_panel.clone(), window, cx);
        git_panel
    });
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt"]
    });

    let icons = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            (
                panel.read(cx).icon(window, cx),
                git_panel.read(cx).icon(window, cx),
            )
        })
    };
    assert_eq!(icons(cx), (Some(IconName::GitCommit), None));
    cx.dispatch_action(git_ui::git_panel::FocusEditor);
    cx.run_until_parked();
    cx.update(|window, cx| {
        let editor: &Entity<Editor> = &panel.read(cx).editor;
        assert!(editor.focus_handle(cx).is_focused(window));
        // Nothing was ticked, so the active changelist is.
        assert!(panel.read(cx).changes.read(cx).has_ticks());
    });

    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.git_panel.get_or_insert_default().commit_window = Some(false);
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(icons(cx), (None, Some(IconName::GitBranch)));
    cx.dispatch_action(ToggleFocus);
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(git_panel.focus_handle(cx).contains_focused(window, cx));
    });
}

#[gpui::test]
async fn the_list_is_driven_by_the_keyboard(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let root = directory.path();
    write(root, "a.txt", "two\n");
    write(root, "b.txt", "two\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt", "b.txt"]
    });
    panel.update_in(cx, |panel, window, cx| {
        panel.list_focus_handle.focus(window, cx)
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("down down space");
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.selected, Some(1));
        assert_eq!(
            panel.tick_of(&panel.rows[1], cx),
            Some(ToggleState::Selected)
        );
        assert_eq!(
            panel.tick_of(&panel.rows[2], cx),
            Some(ToggleState::Unselected)
        );
    });
    cx.simulate_keystrokes("left left");
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.selected, Some(0));
        assert_eq!(panel.rows.len(), 1);
    });
    cx.simulate_keystrokes("right space");
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.rows.len(), 3);
        assert_eq!(
            panel.tick_of(&panel.rows[0], cx),
            Some(ToggleState::Selected)
        );
    });
    cx.simulate_keystrokes("tab");
    cx.update(|window, cx| {
        assert!(panel.read(cx).editor.focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
async fn test_escape_in_the_tree_goes_back_to_the_editor(cx: &mut TestAppContext) {
    init_test(cx);
    let repository = repository_with(&[("a.txt", "one\n")]);
    let root = repository.path();
    write(root, "a.txt", "two\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    let item = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(root.join("a.txt"), Default::default(), window, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    panel.update_in(cx, |panel, window, cx| {
        panel.list_focus_handle.focus(window, cx)
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(item.item_focus_handle(cx).contains_focused(window, cx));
    });
}

#[gpui::test]
async fn test_a_short_window_keeps_the_files_and_the_buttons(cx: &mut TestAppContext) {
    init_test(cx);
    let repository = repository_with(&[("a.txt", "one\n")]);
    let root = repository.path();
    write(root, "a.txt", "two\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    panel.update_in(cx, |panel, window, cx| {
        let message = "A long message\n".repeat(20);
        panel
            .editor
            .update(cx, |editor, cx| editor.set_text(message, window, cx));
    });
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(340.)));
    cx.run_until_parked();

    let mut bounds = |selector: &'static str| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
    };
    let window_of_commits = bounds("commit-panel");
    let buttons = bounds("commit-buttons");
    assert!(
        buttons.bottom() <= window_of_commits.bottom(),
        "{buttons:?} in {window_of_commits:?}"
    );
    let list = bounds("commit-list");
    assert!(list.size.height >= gpui::px(40.), "{list:?}");
    let message = bounds("commit-message");
    assert!(message.bottom() <= buttons.top(), "{message:?}");
}

struct TitleBar;

impl Render for TitleBar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w_full().h(gpui::px(40.))
    }
}

#[gpui::test]
async fn test_a_low_window_keeps_the_status_bar(cx: &mut TestAppContext) {
    init_test(cx);
    let repository = repository_with(&[("a.txt", "one\n")]);
    let root = repository.path();
    write(root, "a.txt", "two\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    // With a title bar above, the panels have less than the height of the window.
    workspace.update_in(cx, |workspace, window, cx| {
        let title_bar = cx.new(|_| TitleBar);
        workspace.set_titlebar_item(title_bar.into(), window, cx);
    });
    let height = gpui::px(270.);
    cx.simulate_resize(gpui::size(gpui::px(900.), height));
    cx.run_until_parked();

    let status_bar = cx
        .debug_bounds("status-bar")
        .expect("the status bar is drawn");
    assert!(status_bar.bottom() <= height, "{status_bar:?}");
}

fn panel_rows(panel: &CommitPanel) -> Vec<(usize, String)> {
    panel
        .rows
        .iter()
        .zip(&panel.levels)
        .map(|(row, level)| {
            let name = match row {
                Row::List(_) => "list".to_string(),
                Row::Group(name) => name.to_string(),
                Row::Folder { name, .. } => format!("{name}/"),
                Row::File { path, .. } => path.rsplit('/').next().unwrap().to_string(),
                other => format!("{other:?}"),
            };
            (*level, name)
        })
        .collect()
}

#[gpui::test]
async fn files_are_grouped_by_folder(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[
        ("a/b/one.txt", "one\n"),
        ("a/b/two.txt", "one\n"),
        ("root.txt", "one\n"),
    ]);
    let root = directory.path();
    for path in ["a/b/one.txt", "a/b/two.txt", "root.txt", "new/file.txt"] {
        write(root, path, "changed\n");
    }
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel).len() == 4
    });
    let expected = [
        (0, "list"),
        (1, "a/b/"),
        (2, "one.txt"),
        (2, "two.txt"),
        (1, "root.txt"),
        (0, UNVERSIONED),
        (1, "new/"),
        (2, "file.txt"),
    ]
    .map(|(level, name)| (level, name.to_string()));
    panel.update(cx, |panel, cx| {
        assert_eq!(panel_rows(panel), expected);
        // The tick of a folder is the tick of its files.
        panel.toggle_row(1, cx);
        assert_eq!(
            panel.tick_of(&panel.rows[2].clone(), cx),
            Some(ToggleState::Selected)
        );
        assert_eq!(
            panel.tick_of(&panel.rows[0].clone(), cx),
            Some(ToggleState::Indeterminate)
        );
        panel.set_open(1, false, cx);
        assert_eq!(file_names(panel), ["root.txt", "file.txt"]);
        assert_eq!(panel.files_in_order(cx).len(), 4);

        let grouping = crate::messages::Grouping {
            by_folder: false,
            ..Default::default()
        };
        panel.set_grouping(grouping, cx);
        assert_eq!(
            file_names(panel),
            ["one.txt", "two.txt", "root.txt", "file.txt"]
        );
    });
}

#[gpui::test]
async fn a_new_todo_stops_the_commit_and_keeps_the_message(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "TODO: old\n")]);
    let root = directory.path();
    write(root, "a.txt", "TODO: old\nTODO: new\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    panel.update(cx, |panel, cx| {
        panel.set_checks(
            CommitChecks {
                looks_for_todos: true,
                ..CommitChecks::default()
            },
            cx,
        );
    });
    tick_file(&panel, "a.txt", cx);
    let notice = commit(&panel, "With a comment", cx);
    assert_eq!(notice.commit_anyway, Some(AfterCommit::Nothing));
    let details = notice.details.unwrap();
    assert!(details.contains("a.txt, line 2: TODO: new"), "{details}");
    assert!(!details.contains("old"), "{details}");
    assert_eq!(run_git(root, &["log", "--format=%s"]), "base");
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.message(cx), "With a comment");
        assert!(panel.changes.read(cx).has_ticks());
    });

    panel.update_in(cx, |panel, window, cx| {
        panel.commit_ticked(AfterCommit::Nothing, window, cx)
    });
    wait_for(&panel, cx, "the commit", |panel, _| {
        panel.busy.is_none() && panel.notice.is_some()
    });
    assert_eq!(
        run_git(root, &["log", "--format=%s"]),
        "With a comment\nbase"
    );
}

#[gpui::test]
async fn an_earlier_commit_is_amended_with_another_author(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n")]);
    let root = directory.path();
    write(root, "b.txt", "one\n");
    run_git(root, &["add", "b.txt"]);
    run_git(root, &["commit", "--quiet", "-m", "second"]);
    write(root, "a.txt", "two\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, cx| {
        file_names(panel) == ["a.txt"]
            && panel
                .project
                .read(cx)
                .active_repository(cx)
                .is_some_and(|repository| repository.read(cx).head_commit.is_some())
    });
    panel.update_in(cx, |panel, window, cx| {
        panel.set_message("draft", window, cx);
        panel.toggle_amend(&ToggleAmend, window, cx);
    });
    wait_for(&panel, cx, "the commits", |panel, _| {
        panel.can_choose_amended()
    });
    panel.update_in(cx, |panel, window, cx| {
        assert_eq!(panel.message(cx), "second");
        panel.amend_commit_at(1, window, cx);
        assert_eq!(panel.message(cx), "base");
        panel.author = Some(amend::parse_author("Some Body <some@example.com>").unwrap());
    });
    tick_file(&panel, "a.txt", cx);
    let notice = commit(&panel, "better base", cx);
    assert!(!notice.is_error, "{notice:?}");
    assert_eq!(
        run_git(root, &["log", "--format=%an: %s"]),
        "Test: second\nSome Body: better base"
    );
    assert_eq!(run_git(root, &["show", "HEAD~1:a.txt"]), "two");
    assert_eq!(run_git(root, &["status", "--porcelain"]), "");
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.message(cx), "draft");
        assert_eq!(panel.author, None);
    });

    for text in ["", "Name", "<a@b>", "Name <>", "Name <a> <b>"] {
        assert!(amend::parse_author(text).is_err(), "{text}");
    }
}

#[gpui::test]
async fn a_cancelled_question_changes_nothing(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n")]);
    let root = directory.path();
    write(root, "a.txt", "two\n");
    write(root, "new.txt", "new\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt", "new.txt"]
    });
    let select = |name: &str, cx: &mut VisualTestContext| {
        panel.update(cx, |panel, _| {
            panel.selected = Some(index_of_file(panel, name));
        });
    };

    select("a.txt", cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.rollback(&Rollback, window, cx)
    });
    assert!(cx.pending_prompt().unwrap().1.contains("a.txt"));
    cx.simulate_prompt_answer("Cancel");
    select("new.txt", cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.delete_selected(&DeleteSelected, window, cx)
    });
    assert!(cx.pending_prompt().unwrap().1.contains("new.txt"));
    cx.simulate_prompt_answer("Cancel");
    panel.update_in(cx, |panel, window, cx| {
        panel.ask_to_ignore(IgnoreFile::Gitignore, window, cx)
    });
    assert!(cx.pending_prompt().unwrap().1.contains("new.txt"));
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(read(root, "a.txt"), "two\n");
    assert_eq!(read(root, "new.txt"), "new\n");
    assert!(!root.join(".gitignore").exists());

    panel.update_in(cx, |panel, window, cx| {
        panel.ask_to_ignore(IgnoreFile::Exclude, window, cx)
    });
    cx.simulate_prompt_answer("Add");
    wait_for(&panel, cx, "the ignored file", |panel, _| {
        panel.busy.is_none() && file_names(panel) == ["a.txt"]
    });
    assert_eq!(read(root, "new.txt"), "new\n");
}

#[gpui::test]
async fn a_patch_is_applied_as_a_whole_or_not_at_all(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let root = directory.path();
    write(root, "a.txt", "two\n");
    write(root, "b.txt", "two\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt", "b.txt"]
    });
    panel.update_in(cx, |panel, window, cx| {
        panel.selected = Some(0);
        panel.copy_as_patch(&CopyAsPatch, window, cx);
    });
    wait_for(&panel, cx, "the patch", |panel, _| panel.notice.is_some());
    let patch = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap();
    assert!(patch.contains("+++ b/a.txt"), "{patch}");
    // Git itself understands the patch.
    write(root, ".git/feather.patch", &patch);
    run_git(
        root,
        &["apply", "--reverse", "--check", ".git/feather.patch"],
    );

    // One of the two files has other lines now, so the other one is not changed either.
    write(root, "a.txt", "one\n");
    write(root, "b.txt", "other\n");
    let apply = |cx: &mut VisualTestContext| {
        panel.update_in(cx, |panel, window, cx| {
            panel.notice = None;
            panel.ask_to_apply(&patch, window, cx)
        });
        for _ in 0..POLL_COUNT {
            cx.run_until_parked();
            if cx.has_pending_prompt() {
                break;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        let (_, detail) = cx.pending_prompt().unwrap();
        assert!(detail.contains("a.txt\nb.txt"), "{detail}");
        cx.simulate_prompt_answer("Apply");
        cx.run_until_parked();
    };
    apply(cx);
    wait_for(&panel, cx, "the refusal", |panel, _| {
        panel.busy.is_none() && panel.notice.is_some()
    });
    panel.read_with(cx, |panel, _| {
        let notice = panel.notice.as_ref().unwrap();
        assert!(
            notice.is_error && notice.text.contains("b.txt"),
            "{notice:?}"
        );
    });
    assert_eq!(read(root, "a.txt"), "one\n");
    assert_eq!(read(root, "b.txt"), "other\n");

    write(root, "b.txt", "one\n");
    apply(cx);
    for _ in 0..POLL_COUNT {
        cx.run_until_parked();
        if read(root, "b.txt") == "two\n" {
            break;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    assert_eq!(read(root, "a.txt"), "two\n");
    assert_eq!(read(root, "b.txt"), "two\n");
}

#[gpui::test]
async fn unshelved_changes_go_to_the_chosen_changelist(cx: &mut TestAppContext) {
    init_test(cx);
    let directory = repository_with(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let root = directory.path();
    write(root, "a.txt", "two\n");
    write(root, "b.txt", "two\n");
    let (_workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the changes", |panel, _| {
        file_names(panel) == ["a.txt", "b.txt"]
    });
    tick_file(&panel, "a.txt", cx);
    panel.update(cx, |panel, cx| panel.shelve_as("Later".into(), cx));
    wait_for(&panel, cx, "the shelf", |panel, cx| {
        panel.busy.is_none()
            && panel.changes.read(cx).shelved().len() == 1
            && file_names(panel) == ["b.txt"]
    });
    panel.update(cx, |panel, cx| {
        let list = panel.changes.read(cx).shelved()[0].file.clone();
        panel.unshelve_as(
            UnshelveRequest {
                parts: vec![(list, None)],
                target: UnshelveTarget::New("Later".into()),
                is_removed: false,
            },
            cx,
        );
    });
    wait_for(&panel, cx, "the changelist", |panel, cx| {
        let lists = panel.changes.read(cx).lists();
        panel.busy.is_none()
            && lists.lists().iter().any(|list| {
                list.name == "Later" && list.files.keys().any(|path| path.ends_with("/a.txt"))
            })
            && lists
                .active()
                .files
                .keys()
                .all(|path| path.ends_with("/b.txt"))
    });
    assert_eq!(read(root, "a.txt"), "two\n");
    panel.read_with(cx, |panel, cx| {
        assert!(!panel.changes.read(cx).shelved()[0].is_unshelved);
    });
}

#[gpui::test]
async fn the_ticks_and_the_message_move_with_the_window(cx: &mut TestAppContext) {
    use workspace::{
        Panel as _, ToolWindowLayout, ToolWindowMode,
        feather_side_windows::{offer_own_window, side_windows_of},
    };

    init_test(cx);
    cx.update(|cx| offer_own_window(CommitPanel::load, cx));
    let directory = repository_with(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
    write(directory.path(), "a.txt", "changed\n");
    write(directory.path(), "b.txt", "changed\n");
    let (workspace, panel, cx) = open_panel(directory.path(), cx).await;
    wait_for(&panel, cx, "two files", |panel, _| {
        file_names(panel).len() == 2
    });
    tick_file(&panel, "b.txt", cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.set_message("Say why", window, cx);
    });
    let main_window = cx
        .update(|window, _| window.window_handle())
        .downcast::<MultiWorkspace>()
        .unwrap();

    let set_mode = |mode: ToolWindowMode, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            ToolWindowLayout::set(CommitPanel::panel_key(), cx, |preferences| {
                preferences.mode = mode
            })
        });
        cx.run_until_parked();
    };
    let shown = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.panel_of_project::<CommitPanel>(cx).unwrap()
        })
    };
    #[track_caller]
    fn check(panel: &Entity<CommitPanel>, cx: &mut VisualTestContext) {
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.message(cx), "Say why");
            assert_eq!(file_names(panel).len(), 2);
            for (name, tick) in [
                ("a.txt", ToggleState::Unselected),
                ("b.txt", ToggleState::Selected),
            ] {
                let row = panel.rows[index_of_file(panel, name)].clone();
                assert_eq!(panel.tick_of(&row, cx), Some(tick), "{name}");
            }
        });
    }

    set_mode(ToolWindowMode::Window, cx);
    let own_windows = cx.update(|_, cx| side_windows_of(main_window, cx));
    assert_eq!(own_windows.len(), 1);
    let in_window = shown(cx);
    assert_ne!(in_window, panel);
    check(&in_window, cx);

    // Hidden and shown again, it is a new panel each time.
    drop(in_window);
    for _ in 0..2 {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.hide_tool_window(panel.entity_id(), window, cx)
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(side_windows_of(main_window, cx).is_empty()));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.focus_panel::<CommitPanel>(window, cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(side_windows_of(main_window, cx).len(), 1));
        check(&shown(cx), cx);
    }

    set_mode(ToolWindowMode::DockPinned, cx);
    cx.update(|_, cx| assert!(side_windows_of(main_window, cx).is_empty()));
    let in_dock = workspace.read_with(cx, |workspace, cx| {
        workspace.panel::<CommitPanel>(cx).unwrap()
    });
    assert_ne!(in_dock, panel);
    check(&in_dock, cx);
}
