//! The Commit window in a window of its own: whatever happens to that window, the message, the ticks
//! and a commit that runs are not lost.

use super::*;
use git_ui::feather_git_window::GitWindow;
use gpui::AnyWindowHandle;
use pretty_assertions::assert_eq;
use workspace::{
    ToolWindowLayout, ToolWindowMode,
    feather_side_windows::{offer_own_window, side_windows_of},
};

fn set_mode(mode: ToolWindowMode, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        ToolWindowLayout::set(CommitPanel::panel_key(), cx, |preferences| {
            preferences.mode = mode
        })
    });
    cx.run_until_parked();
}

fn own_windows(cx: &mut VisualTestContext) -> Vec<AnyWindowHandle> {
    cx.update(|window, cx| {
        let main_window = window.window_handle().downcast::<MultiWorkspace>().unwrap();
        side_windows_of(main_window, cx)
            .into_iter()
            .map(AnyWindowHandle::from)
            .collect()
    })
}

/// As the X in its title bar does.
fn close_own_window(cx: &mut VisualTestContext) {
    let [own_window] = own_windows(cx)[..] else {
        panic!("there is no window of its own, or more than one");
    };
    own_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(own_windows(cx).is_empty());
}

fn shown_panel(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<CommitPanel> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.panel_of_project::<CommitPanel>(cx).unwrap()
    })
}

fn show_again(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<CommitPanel>(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(own_windows(cx).len(), 1);
}

#[track_caller]
fn start_amending(
    panel: &Entity<CommitPanel>,
    own_window: AnyWindowHandle,
    message: &str,
    cx: &mut VisualTestContext,
) {
    wait_for(panel, cx, "the last commit", |panel, cx| {
        panel
            .project
            .read(cx)
            .active_repository(cx)
            .is_some_and(|repository| repository.read(cx).head_commit.is_some())
    });
    own_window
        .update(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.toggle_amend(&ToggleAmend, window, cx);
                panel.set_message(message, window, cx);
                panel.commit(&Commit, window, cx);
                assert_eq!(panel.busy, Some("Running commit checks…"));
            })
        })
        .unwrap();
}

#[gpui::test]
async fn a_closed_window_gives_its_state_to_the_dock(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| offer_own_window(CommitPanel::load, cx));
    let directory = repository_with(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let root = directory.path();
    write(root, "a.txt", "changed\n");
    write(root, "b.txt", "changed\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "two files", |panel, _| {
        file_names(panel).len() == 2
    });
    tick_file(&panel, "b.txt", cx);

    set_mode(ToolWindowMode::Window, cx);
    let in_window = shown_panel(&workspace, cx);
    assert_ne!(in_window, panel);
    panel.read_with(cx, |panel, _| assert!(panel.is_stand_in));
    own_windows(cx)[0]
        .update(cx, |_, window, cx| {
            in_window.update(cx, |panel, cx| panel.set_message("Say why", window, cx));
        })
        .unwrap();
    drop(in_window);

    // The hidden panel has it before the mode changes. That is one mode for all projects, and it
    // does nothing in a project whose window is hidden.
    close_own_window(cx);
    panel.read_with(cx, |panel, cx| {
        assert!(!panel.is_stand_in);
        assert_eq!(panel.message(cx), "Say why");
    });

    set_mode(ToolWindowMode::DockPinned, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        assert_eq!(
            workspace.focus_panel::<CommitPanel>(window, cx).as_ref(),
            Some(&panel)
        );
    });
    cx.run_until_parked();
    assert!(own_windows(cx).is_empty());
    write(root, "c.txt", "new\n");
    panel.update(cx, |panel, cx| {
        let repository = panel.project.read(cx).active_repository(cx).unwrap();
        repository.update(cx, |repository, cx| repository.rescan(cx));
    });
    wait_for(&panel, cx, "the new file", |panel, _| {
        file_names(panel).len() == 3
    });

    let notice = commit(&panel, "Say why", cx);
    assert!(!notice.is_error, "{notice:?}");
    assert_eq!(
        run_git(root, &["show", "--format=%s", "--name-status", "HEAD"]),
        "Say why\n\nM\tb.txt"
    );
}

#[gpui::test]
async fn a_commit_goes_on_when_its_window_changes(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| offer_own_window(CommitPanel::load, cx));
    let directory = repository_with(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let root = directory.path();
    write(root, "a.txt", "changed\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    tick_file(&panel, "a.txt", cx);
    panel.update(cx, |panel, cx| {
        panel.set_checks(
            CommitChecks {
                looks_for_todos: true,
                ..CommitChecks::default()
            },
            cx,
        );
    });
    let main_window = cx.update(|window, _| window.window_handle());
    let is_done = |panel: &CommitPanel, _: &App| panel.busy.is_none() && panel.notice.is_some();

    // From the dock to a window.
    start_amending(&panel, main_window, "Amended once", cx);
    set_mode(ToolWindowMode::Window, cx);
    let in_window = shown_panel(&workspace, cx);
    assert_ne!(in_window, panel);
    wait_for(&in_window, cx, "the first commit", is_done);
    in_window.read_with(cx, |panel, cx| {
        assert!(!panel.notice.as_ref().unwrap().is_error);
        assert!(!panel.is_amending());
        assert_eq!(panel.message(cx), "");
    });
    assert_eq!(run_git(root, &["log", "--format=%s"]), "Amended once");
    assert_eq!(run_git(root, &["show", "HEAD:a.txt"]), "changed");

    // The window closes meanwhile.
    write(root, "b.txt", "changed\n");
    wait_for(&in_window, cx, "the next change", |panel, _| {
        file_names(panel) == ["b.txt"]
    });
    tick_file(&in_window, "b.txt", cx);
    let own_window = own_windows(cx)[0];
    start_amending(&in_window, own_window, "Amended twice", cx);
    drop(in_window);
    close_own_window(cx);
    wait_for(&panel, cx, "the second commit", is_done);
    assert_eq!(run_git(root, &["log", "--format=%s"]), "Amended twice");
    assert_eq!(run_git(root, &["show", "HEAD:b.txt"]), "changed");

    // How it ended is there when the window opens again.
    show_again(&workspace, cx);
    let in_window = shown_panel(&workspace, cx);
    in_window.read_with(cx, |panel, _| {
        assert!(
            panel
                .notice
                .as_ref()
                .unwrap()
                .text
                .starts_with("Committed ")
        );
    });
}

#[gpui::test]
async fn commit_and_push_asks_in_the_window_of_the_commit(cx: &mut TestAppContext) {
    const QUIET_POLLS: usize = 50;

    init_test(cx);
    cx.update(|cx| offer_own_window(CommitPanel::load, cx));
    let directory = repository_with(&[("a.txt", "a\n")]);
    let root = directory.path();
    write(root, "a.txt", "changed\n");
    let (workspace, panel, cx) = open_panel(root, cx).await;
    let loaded = workspace.update_in(cx, |_, window, cx| {
        cx.spawn_in(window, async move |workspace, cx| {
            let git_window = GitWindow::load(workspace.clone(), cx.clone()).await?;
            workspace.update_in(cx, |workspace, window, cx| {
                workspace.add_panel(git_window, window, cx);
            })
        })
    });
    loaded.await.unwrap();
    wait_for(&panel, cx, "the change", |panel, _| {
        file_names(panel) == ["a.txt"]
    });
    tick_file(&panel, "a.txt", cx);
    set_mode(ToolWindowMode::Window, cx);
    let in_window = shown_panel(&workspace, cx);
    let own_window = own_windows(cx)[0];
    own_window
        .update(cx, |_, window, cx| {
            in_window.update(cx, |panel, cx| {
                panel.set_message("Say why", window, cx);
                panel.commit_and_push(&CommitAndPush, window, cx);
            });
        })
        .unwrap();
    wait_for(&in_window, cx, "the commit", |panel, _| {
        panel.busy.is_none() && panel.notice.is_some()
    });
    assert_eq!(run_git(root, &["log", "--format=%s"]), "Say why\nbase");
    let own_workspace = in_window.read_with(cx, |panel, _| panel.workspace.upgrade().unwrap());
    assert_ne!(own_workspace, workspace);
    own_window
        .update(cx, |_, window, cx| {
            own_workspace.update(cx, |workspace, cx| {
                assert!(workspace.has_active_modal(window, cx));
            });
        })
        .unwrap();
    workspace.update_in(cx, |workspace, window, cx| {
        assert!(!workspace.has_active_modal(window, cx));
    });

    // A Git process that outlives the test aborts the whole test program.
    for _ in 0..QUIET_POLLS {
        cx.run_until_parked();
        std::thread::sleep(POLL_INTERVAL);
    }
}
