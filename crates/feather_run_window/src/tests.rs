use crate::{
    RunPanel, RunState, RunView,
    run_panel::{prepare, with_exit_code},
    run_view::{NewRun, RunViewEvent, RunningTests},
    test_command::detect,
    test_tree::{TestEvent, TestState},
};
use futures::channel::mpsc;
use gpui::{
    App, AppContext as _, Entity, Task, TaskExt as _, TestAppContext, VisualTestContext, Window,
};
use project::{Project, TaskSourceKind};
use settings::Settings as _;
use std::{cell::RefCell, path::PathBuf, process::ExitStatus, rc::Rc, time::Duration};
use task::{
    RevealStrategy, RevealTarget, Shell, ShellKind, SpawnInTerminal, TaskContext, TaskTemplate,
};
use terminal::{TerminalBuilder, terminal_settings::TerminalSettings};
use ui::IconName;
use util::paths::PathStyle;
use workspace::{
    AppState, MultiWorkspace, Pane, SaveIntent, TerminalProvider, Workspace, dock::Panel as _,
};

#[cfg(windows)]
const LONG_COMMAND: &str = "ping -n 120 127.0.0.1";
#[cfg(not(windows))]
const LONG_COMMAND: &str = "sleep 120";

/// What went to the Terminal window.
#[derive(Clone, Default)]
struct Shells(Rc<RefCell<Vec<String>>>);

impl TerminalProvider for Shells {
    fn spawn(
        &self,
        task: SpawnInTerminal,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Option<anyhow::Result<ExitStatus>>> {
        self.0.borrow_mut().push(task.full_label);
        Task::ready(None)
    }
}

struct Fixture {
    workspace: Entity<Workspace>,
    panel: Entity<RunPanel>,
    pane: Entity<Pane>,
    shells: Shells,
}

async fn open(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    // The programs of the runs are real.
    cx.executor().allow_parking();
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        editor::init(cx);
        terminal_view::init(cx);
        feather_run::init(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let shells = Shells::default();
    workspace.update(cx, |workspace, _| {
        workspace.set_terminal_provider(shells.clone());
    });
    let loading = workspace.update_in(cx, |_, window, cx| {
        let workspace = cx.weak_entity();
        window.spawn(cx, async move |cx| {
            RunPanel::load(workspace, cx.clone()).await
        })
    });
    let panel = loading.await.expect("the panel loads");
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_panel(panel.clone(), window, cx);
    });
    let pane = panel.read_with(cx, |panel, _| panel.pane().expect("the panel has tabs"));
    cx.run_until_parked();
    let fixture = Fixture {
        workspace,
        panel,
        pane,
        shells,
    };
    (fixture, cx)
}

impl Fixture {
    fn start(&self, label: &str, command: &str, target: RevealTarget, cx: &mut VisualTestContext) {
        let task = TaskTemplate {
            label: label.to_string(),
            command: command.to_string(),
            cwd: Some(std::env::temp_dir().to_string_lossy().into_owned()),
            reveal_target: target,
            ..TaskTemplate::default()
        }
        .resolve_task("test", &TaskContext::default())
        .expect("the task has all it needs");
        self.workspace.update_in(cx, |workspace, window, cx| {
            workspace.schedule_resolved_task(TaskSourceKind::UserInput, task, true, window, cx);
        });
        cx.run_until_parked();
    }

    fn views(&self, cx: &mut VisualTestContext) -> Vec<Entity<RunView>> {
        self.panel.read_with(cx, |panel, cx| panel.views(cx))
    }

    /// The name and the state of each tab.
    fn tabs(&self, cx: &mut VisualTestContext) -> Vec<(String, RunState)> {
        self.views(cx)
            .iter()
            .map(|view| {
                view.read_with(cx, |view, _| (view.task().full_label.clone(), view.state()))
            })
            .collect()
    }

    async fn wait_for_tabs(&self, tabs: &[(&str, RunState)], cx: &mut VisualTestContext) {
        let expected = tabs
            .iter()
            .map(|(name, state)| (name.to_string(), *state))
            .collect::<Vec<_>>();
        // The clock of the tests is not that of the programs.
        for _ in 0..3000 {
            cx.run_until_parked();
            if self.tabs(cx) == expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
            cx.background_executor.timer(Duration::from_millis(1)).await;
        }
        assert_eq!(self.tabs(cx), expected);
    }

    fn close_tab(&self, cx: &mut VisualTestContext) {
        let view = self.views(cx).remove(0);
        self.pane.update_in(cx, |pane, window, cx| {
            pane.close_item_by_id(view.entity_id(), SaveIntent::Close, window, cx)
                .detach_and_log_err(cx);
        });
        cx.run_until_parked();
    }
}

fn ended(code: i32) -> RunState {
    RunState::Finished { code: Some(code) }
}

#[gpui::test]
async fn a_run_has_a_tab_with_its_exit_code(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.start("Fails", "exit 3", RevealTarget::Dock, cx);
    fixture.wait_for_tabs(&[("Fails", ended(3))], cx).await;
    fixture.views(cx)[0].read_with(cx, |view, cx| {
        assert_eq!(view.status(cx), "Process finished with exit code 3");
    });

    // A second run takes the tab over, and another task gets its own.
    let first = fixture.views(cx)[0].entity_id();
    fixture.start("Fails", "exit 4", RevealTarget::Dock, cx);
    fixture.wait_for_tabs(&[("Fails", ended(4))], cx).await;
    assert_ne!(fixture.views(cx)[0].entity_id(), first);
    fixture.start("Other", "exit 0", RevealTarget::Dock, cx);
    fixture
        .wait_for_tabs(&[("Fails", ended(4)), ("Other", ended(0))], cx)
        .await;
    assert!(fixture.shells.0.borrow().is_empty());

    // Only a task that asks for a tab in the editor goes past the Run window.
    fixture.start("In the editor", "exit 0", RevealTarget::Center, cx);
    assert_eq!(*fixture.shells.0.borrow(), ["In the editor"]);
    assert_eq!(fixture.tabs(cx).len(), 2);
}

#[gpui::test]
async fn a_pinned_tab_is_not_reused(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.start("Task", "exit 0", RevealTarget::Dock, cx);
    fixture.wait_for_tabs(&[("Task", ended(0))], cx).await;
    let pinned = fixture.views(cx)[0].entity_id();
    fixture.pane.update(cx, |pane, _| pane.set_pinned_count(1));

    fixture.start("Task", "exit 1", RevealTarget::Dock, cx);
    fixture
        .wait_for_tabs(&[("Task", ended(0)), ("Task", ended(1))], cx)
        .await;
    assert_eq!(fixture.views(cx)[0].entity_id(), pinned);
}

#[gpui::test]
async fn a_running_program_is_asked_about(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.start("Server", LONG_COMMAND, RevealTarget::Dock, cx);
    let running = [("Server", RunState::Running)];
    fixture.wait_for_tabs(&running, cx).await;
    let first = fixture.views(cx)[0].entity_id();

    fixture.close_tab(cx);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(fixture.views(cx)[0].entity_id(), first);

    // Another run of the same thing asks too.
    fixture.start("Server", LONG_COMMAND, RevealTarget::Dock, cx);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(fixture.views(cx)[0].entity_id(), first);
    fixture.start("Server", LONG_COMMAND, RevealTarget::Dock, cx);
    cx.simulate_prompt_answer("Stop and Rerun");
    for _ in 0..3000 {
        cx.run_until_parked();
        let views = fixture.views(cx);
        if views.first().is_some_and(|view| view.entity_id() != first) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        cx.background_executor.timer(Duration::from_millis(1)).await;
    }
    assert_ne!(fixture.views(cx)[0].entity_id(), first);
    fixture.wait_for_tabs(&running, cx).await;

    fixture.close_tab(cx);
    cx.simulate_prompt_answer("Terminate");
    cx.run_until_parked();
    assert!(fixture.views(cx).is_empty());
}

#[gpui::test]
async fn all_runs_end_with_their_window(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.start("Server", LONG_COMMAND, RevealTarget::Dock, cx);
    fixture
        .wait_for_tabs(&[("Server", RunState::Running)], cx)
        .await;
    fixture.panel.update_in(cx, |panel, window, cx| {
        assert!(panel.is_running("Server", cx));
        assert_eq!(panel.terminals(cx).len(), 1);
        panel.end_all(window, cx);
    });
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(fixture.views(cx).is_empty());
}

#[gpui::test]
async fn tests_that_cannot_be_built_say_why(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    // Its output comes through the pipe of a test run.
    fixture.start(
        "Tests",
        "cargo test --manifest-path missing-feather-project/Cargo.toml",
        RevealTarget::Dock,
        cx,
    );
    fixture.wait_for_tabs(&[("Tests", ended(101))], cx).await;
    fixture.views(cx)[0].read_with(cx, |view, cx| {
        assert!(view.results().is_some());
        assert_eq!(
            view.status(cx),
            "No tests were found. Process finished with exit code 101"
        );
        let output = view.console().read(cx).terminal().read(cx).get_content();
        assert!(output.contains("missing-feather-project"), "{output}");
    });
}

fn finished(name: &str, state: TestState) -> TestEvent {
    TestEvent::Finished {
        path: vec!["demo".to_string(), name.to_string()],
        state,
        duration: None,
    }
}

#[gpui::test]
async fn a_test_run_shows_the_output_of_the_chosen_test(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (sender, events) = mpsc::unbounded();
    let view = fixture.workspace.update_in(cx, |workspace, window, cx| {
        let settings = TerminalSettings::get_global(cx).clone();
        let builder = TerminalBuilder::new_display_only(
            settings.cursor_shape,
            settings.alternate_scroll,
            settings.max_scroll_history_lines,
            window.window_handle().window_id().as_u64(),
            cx.background_executor(),
            PathStyle::local(),
        );
        let run = NewRun {
            task: SpawnInTerminal {
                full_label: "Tests".to_string(),
                command: Some("cargo test".to_string()),
                ..SpawnInTerminal::default()
            },
            terminal: cx.new(|cx| builder.subscribe(cx)),
            tests: Some(RunningTests {
                command: detect("cargo test").expect("it runs tests"),
                events,
            }),
            icon: IconName::Check,
        };
        cx.new(|cx| RunView::new(run, workspace, true, window, cx))
    });
    let reruns = Rc::new(RefCell::new(0));
    let _subscription = cx.update(|_, cx| {
        let reruns = reruns.clone();
        cx.subscribe(&view, move |_, event: &RunViewEvent, _| {
            if matches!(event, RunViewEvent::RerunFailedRequested) {
                *reruns.borrow_mut() += 1;
            }
        })
    });
    fixture.pane.update_in(cx, |pane, window, cx| {
        pane.add_item(Box::new(view.clone()), true, true, None, window, cx);
    });
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<RunPanel>(window, cx);
    });

    sender
        .unbounded_send(vec![
            TestEvent::Expected(2),
            finished("one", TestState::Passed),
            TestEvent::Output {
                path: vec!["demo".to_string(), "two".to_string()],
                text: "left is not right\n".to_string(),
            },
            finished("two", TestState::Failed),
        ])
        .expect("the view listens");
    cx.run_until_parked();
    cx.dispatch_action(crate::RerunFailedTests);
    assert_eq!(*reruns.borrow(), 0, "the tests still run");
    view.read_with(cx, |view, cx| {
        assert!(view.is_running());
        assert_eq!(view.status(cx), "Tests failed: 1, passed: 1 of 2 tests");
        assert_eq!(view.shown_console().entity_id(), view.console().entity_id());
    });

    drop(sender);
    cx.run_until_parked();
    cx.dispatch_action(crate::NextFailedTest);
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert_eq!(view.state(), RunState::Finished { code: None });
        let console = view.shown_console().read(cx);
        let output = console.terminal().read(cx).get_content();
        assert!(output.contains("left is not right"), "{output}");
    });
    cx.dispatch_action(crate::RerunFailedTests);
    cx.run_until_parked();
    assert_eq!(*reruns.borrow(), 1);
}

fn command(command: &str, arguments: &[&str]) -> SpawnInTerminal {
    SpawnInTerminal {
        command: Some(command.to_string()),
        args: arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect(),
        cwd: Some(PathBuf::from("project")),
        reveal: RevealStrategy::NoFocus,
        ..SpawnInTerminal::default()
    }
}

fn shell() -> Shell {
    Shell::Program("bash".to_string())
}

#[test]
fn only_a_test_run_is_changed() {
    let run = prepare(&command("cargo", &["test"]), shell(), false, true, &[])
        .expect("nothing is asked for that it cannot do");
    assert!(run.filter.is_some());
    assert_eq!(
        run.task.env.get("CARGO_TERM_COLOR").map(String::as_str),
        Some("always")
    );

    let run = prepare(&command("pytest", &["tests"]), shell(), false, true, &[])
        .expect("nothing is asked for that it cannot do");
    assert_eq!(run.task.command_label, "pytest -vv --durations=0 tests");

    for task in [
        command("cargo", &["run"]),
        command("cargo", &["test", "--", "--list"]),
    ] {
        let run = prepare(&task, shell(), false, true, &[]).expect("it runs as it is");
        assert!(run.filter.is_none() && run.tests.is_none());
        assert!(run.task.env.is_empty());
    }

    // On another machine nothing is read on the way.
    let run = prepare(&command("cargo", &["test"]), shell(), false, false, &[])
        .expect("it runs as it is");
    assert!(run.filter.is_none() && run.tests.is_none());
}

#[test]
fn chosen_tests_need_a_command_that_can_take_them() {
    let only = [vec!["demo".to_string(), "adds".to_string()]];
    let run = prepare(&command("cargo", &["test"]), shell(), false, true, &only)
        .expect("cargo takes names");
    assert_eq!(run.task.command_label, "cargo test -- --exact adds");
    assert!(prepare(&command("cargo", &["run"]), shell(), false, true, &only).is_err());
}

#[test]
fn powershell_keeps_the_exit_code() {
    assert_eq!(with_exit_code("run", ShellKind::Posix), "run");
    assert!(with_exit_code("run", ShellKind::Pwsh).starts_with("run; "));
    assert!(with_exit_code("run", ShellKind::PowerShell).contains("exit $LASTEXITCODE"));
}
