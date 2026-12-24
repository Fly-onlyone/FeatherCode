//! A side window works with the tool windows of its main window.

use super::{
    closing::{
        Place::{Main, Side},
        state,
    },
    moving::dispatch,
    *,
};
use crate::{
    SaveAll, ToggleLeftDock,
    dock::{DockPosition, PanelHandle as _, test::TestPanel},
    feather_side_windows::{pass_on, pass_on_behind},
};
use anyhow::Result;
use gpui::{AnyWindowHandle, App, AppContext as _, Global, Task, Window, actions};
use pretty_assertions::assert_eq;
use std::process::ExitStatus;
use task::{RevealStrategy, SpawnInTerminal, TaskTemplate};

actions!(
    test_tool_windows,
    [
        /// Stands for an action of a tool window that shows something.
        ShowSomething,
        /// Stands for a step of the debugger.
        TakeStep
    ]
);

#[derive(Default)]
struct Calls(Vec<(AnyWindowHandle, &'static str)>);

impl Global for Calls {}

fn take_calls(cx: &mut TestAppContext) -> Vec<(AnyWindowHandle, &'static str)> {
    cx.update(|cx| std::mem::take(&mut cx.default_global::<Calls>().0))
}

impl Family {
    fn add_panel(&self, cx: &mut TestAppContext) -> Entity<TestPanel> {
        self.main_window
            .update(cx, |_, window, cx| {
                self.main.update(cx, |main, cx| {
                    let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
                    main.add_panel(panel.clone(), window, cx);
                    panel
                })
            })
            .unwrap()
    }

    fn in_side_window<R>(
        &self,
        cx: &mut TestAppContext,
        action: impl FnOnce(&mut Workspace, &mut Window, &mut gpui::Context<Workspace>) -> R,
    ) -> R {
        let result = AnyWindowHandle::from(self.side_window)
            .update(cx, |_, window, cx| {
                self.side.update(cx, |side, cx| action(side, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    fn left_dock_is_open(&self, cx: &TestAppContext) -> bool {
        self.main
            .read_with(cx, |main, cx| main.left_dock().read(cx).is_open())
    }
}

pub(super) fn active_window(cx: &mut TestAppContext) -> Option<AnyWindowHandle> {
    cx.update(|cx| cx.active_window())
}

#[gpui::test]
async fn a_shortcut_shows_the_tool_window_of_the_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let panel = family.add_panel(cx);
    assert!(!family.left_dock_is_open(cx));

    // Also when the tool window has the focus already: it comes to the front and does not close.
    for _ in 0..2 {
        activate(family.side_window, cx);
        let is_shown = family.in_side_window(cx, |side, window, cx| {
            side.toggle_panel_focus::<TestPanel>(window, cx)
        });
        assert!(is_shown);
        assert!(family.left_dock_is_open(cx));
        assert_eq!(active_window(cx), Some(family.main_window.into()));
        AnyWindowHandle::from(family.main_window)
            .update(cx, |_, window, cx| {
                assert!(panel.panel_focus_handle(cx).contains_focused(window, cx));
            })
            .unwrap();
    }
    family.side.read_with(cx, |side, cx| {
        assert!(side.panel::<TestPanel>(cx).is_none());
        assert_eq!(side.panel_of_project::<TestPanel>(cx), Some(panel.clone()));
    });

    // In the main window the same call goes back to the editor.
    let is_shown = AnyWindowHandle::from(family.main_window)
        .update(cx, |_, window, cx| {
            family.main.update(cx, |main, cx| {
                main.toggle_panel_focus::<TestPanel>(window, cx)
            })
        })
        .unwrap();
    assert!(!is_shown);
}

#[gpui::test]
async fn the_shortcut_of_a_dock_works_on_the_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    cx.update(|cx| crate::feather_side_windows::init(cx));
    family.add_panel(cx);
    activate(family.side_window, cx);
    dispatch(family.side_window, ToggleLeftDock, cx);
    assert!(family.left_dock_is_open(cx));
    assert_eq!(active_window(cx), Some(family.main_window.into()));
}

#[gpui::test]
async fn an_action_that_shows_nothing_leaves_the_user_in_the_side_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    cx.update(|cx| {
        pass_on::<ShowSomething>(cx);
        pass_on_behind::<TakeStep>(cx);
    });
    family.main.update(cx, |main, _| {
        main.register_action(|_, _: &ShowSomething, window, cx| {
            let window = window.window_handle();
            cx.default_global::<Calls>().0.push((window, "show"));
        });
        main.register_action(|_, _: &TakeStep, window, cx| {
            let window = window.window_handle();
            cx.default_global::<Calls>().0.push((window, "step"));
        });
    });
    AnyWindowHandle::from(family.main_window)
        .update(cx, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();

    activate(family.side_window, cx);
    dispatch(family.side_window, TakeStep, cx);
    assert_eq!(take_calls(cx), [(family.main_window.into(), "step")]);
    assert_eq!(active_window(cx), Some(family.side_window.into()));

    dispatch(family.side_window, ShowSomething, cx);
    assert_eq!(take_calls(cx), [(family.main_window.into(), "show")]);
    assert_eq!(active_window(cx), Some(family.main_window.into()));
}

#[gpui::test]
async fn what_a_side_window_shows_in_a_tool_window_runs_in_the_main_window(
    cx: &mut TestAppContext,
) {
    let family = Family::new(cx).await;
    for (window, workspace) in [
        (family.main_window, &family.main),
        (family.side_window, &family.side),
    ] {
        let ran_at_once = AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.show_in_main_window(window, cx, |workspace, window, cx| {
                        assert!(!workspace.is_side_window());
                        let window = window.window_handle();
                        cx.default_global::<Calls>().0.push((window, "show"));
                    });
                });
                !cx.default_global::<Calls>().0.is_empty()
            })
            .unwrap();
        assert_eq!(ran_at_once, window == family.main_window);
        cx.run_until_parked();
        assert_eq!(take_calls(cx), [(family.main_window.into(), "show")]);
    }
}

struct Terminals;

impl crate::TerminalProvider for Terminals {
    fn spawn(
        &self,
        task: SpawnInTerminal,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Option<Result<ExitStatus>>> {
        assert_eq!(task.label, "build");
        let window = window.window_handle();
        cx.default_global::<Calls>().0.push((window, "run"));
        Task::ready(Some(Ok(ExitStatus::default())))
    }
}

#[gpui::test]
async fn a_task_of_a_side_window_runs_in_the_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family
        .main
        .update(cx, |main, _| main.set_terminal_provider(Terminals));
    let text = family.file("a.txt", "new", &[Side], cx);
    let other_text = family.file("b.txt", "also new", &[Main], cx);

    for (reveal, front) in [
        (RevealStrategy::Never, family.side_window),
        (RevealStrategy::Always, family.main_window),
    ] {
        activate(family.side_window, cx);
        let task = TaskTemplate {
            label: "build".into(),
            command: "echo".into(),
            save: task::SaveStrategy::All,
            reveal,
            ..Default::default()
        }
        .resolve_task("test", &Default::default())
        .unwrap();
        family.in_side_window(cx, |side, window, cx| {
            side.schedule_resolved_task(
                project::TaskSourceKind::UserInput,
                task,
                false,
                window,
                cx,
            );
        });
        assert_eq!(take_calls(cx), [(family.main_window.into(), "run")]);
        assert_eq!(active_window(cx), Some(front.into()));
    }
    // The task reads the files of both windows.
    assert_eq!(
        state(&text, cx),
        ("new".to_string(), Some("new".to_string()))
    );
    assert_eq!(
        state(&other_text, cx),
        ("also new".to_string(), Some("also new".to_string()))
    );
}

#[gpui::test]
async fn save_all_is_about_the_files_of_every_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Side], cx);
    let other_text = family.file("b.txt", "also new", &[Main, Side], cx);
    dispatch(family.main_window, SaveAll { save_intent: None }, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(state(&text, cx).1, Some("new".to_string()));
    assert_eq!(state(&other_text, cx).1, Some("also new".to_string()));
}

#[gpui::test]
async fn the_active_file_is_that_of_the_window_that_was_active_last(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let active_file = |cx: &TestAppContext| {
        family.project.read_with(cx, |project, cx| {
            let entry = project.active_entry()?;
            let path = project.path_for_entry(entry, cx)?;
            Some(path.path.as_unix_str().to_string())
        })
    };
    activate(family.main_window, cx);
    family.file("a.txt", "a", &[Main], cx);
    assert_eq!(active_file(cx).as_deref(), Some("a.txt"));

    activate(family.side_window, cx);
    family.file("b.txt", "b", &[Side], cx);
    assert_eq!(active_file(cx).as_deref(), Some("b.txt"));
    // Such as a file that a tool window opens while the user is in the side window.
    family.file("c.txt", "c", &[Main], cx);
    assert_eq!(active_file(cx).as_deref(), Some("b.txt"));

    activate(family.main_window, cx);
    assert_eq!(active_file(cx).as_deref(), Some("c.txt"));
    activate(family.side_window, cx);
    assert_eq!(active_file(cx).as_deref(), Some("b.txt"));

    // The main window has it again when the side window is gone.
    family
        .side_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(active_file(cx).as_deref(), Some("c.txt"));
}
