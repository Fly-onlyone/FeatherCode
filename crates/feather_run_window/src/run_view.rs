//! One run as a tab of the Run window: its output, its state, its buttons, and the tree of its
//! tests when it runs tests.

use crate::{
    ClearOutput, CloseRun, NextFailedTest, PreviousFailedTest, Rerun, RerunFailedTests,
    ScrollToEnd, StopRun, ToggleIgnoredTests, TogglePassedTests, ToggleSoftWrap,
    find_test::open_test,
    test_command::TestCommand,
    test_results::{TestResults, TestResultsEvent, state_icon},
    test_tree::{TestEvent, TestState},
};
use futures::{FutureExt as _, StreamExt as _, channel::mpsc::UnboundedReceiver, future::Shared};
use gpui::{
    Action, AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Global, Hsla,
    Render, ScrollHandle, Subscription, Task, WeakEntity, Window,
};
use project::Project;
use settings::Settings as _;
use std::{
    process::ExitStatus,
    time::{Duration, Instant},
};
use task::SpawnInTerminal;
use terminal::{Terminal, TerminalBuilder, terminal_settings::TerminalSettings};
use terminal_view::TerminalView;
use ui::{Divider, Metrics, ProgressBar, ToolWindowHeader, Tooltip, prelude::*};
use util::{ResultExt as _, paths::PathStyle, truncate_and_trailoff};
use workspace::{
    Toast, Workspace,
    item::{Item, ItemEvent, TabContentParams, TabTooltipContent},
    notifications::NotificationId,
    searchable::SearchableItemHandle,
};

const MAX_TAB_TITLE_LENGTH: usize = 40;
/// How long a line can get on one line when the lines are not wrapped. Every line of a terminal
/// takes the memory for its full width.
const UNWRAPPED_COLUMNS: f32 = 300.;
const EVENT_BATCH: usize = 64;

/// What a run is made of when it starts.
pub struct NewRun {
    /// As it was asked for, without what the test runner adds.
    pub task: SpawnInTerminal,
    pub terminal: Entity<Terminal>,
    pub tests: Option<RunningTests>,
    pub icon: IconName,
}

pub struct RunningTests {
    pub command: TestCommand,
    pub events: UnboundedReceiver<Vec<TestEvent>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    /// `None` when the process ended without one, or when nobody can tell it.
    Finished {
        code: Option<i32>,
    },
    Stopped,
}

pub enum RunViewEvent {
    StateChanged,
    /// Another output is shown, so a search has to look there.
    ConsoleChanged,
    RerunRequested,
    RerunFailedRequested,
    CloseRequested,
}

pub struct RunView {
    task: SpawnInTerminal,
    icon: IconName,
    workspace: WeakEntity<Workspace>,
    project: WeakEntity<Project>,
    /// The output of the whole run.
    console: Entity<TerminalView>,
    results: Option<Entity<TestResults>>,
    /// The output of the chosen test.
    test_console: Option<Entity<TerminalView>>,
    state: RunState,
    was_stopped: bool,
    started_at: Instant,
    exit: Shared<Task<Option<ExitStatus>>>,
    wraps_lines: bool,
    console_scroll_handle: ScrollHandle,
    _progress: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// The views that exist, to ask before one with a running program closes.
#[derive(Default)]
struct RunViews(Vec<WeakEntity<RunView>>);

impl Global for RunViews {}

/// The open runs whose program still runs, in any window.
pub fn running_views(cx: &App) -> Vec<Entity<RunView>> {
    cx.try_global::<RunViews>()
        .into_iter()
        .flat_map(|views| &views.0)
        .filter_map(WeakEntity::upgrade)
        .filter(|view| view.read(cx).is_running())
        .collect()
}

impl EventEmitter<RunViewEvent> for RunView {}

impl Focusable for RunView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.results {
            Some(results) => results.focus_handle(cx),
            None => self.console.focus_handle(cx),
        }
    }
}

impl RunView {
    pub fn new(
        run: NewRun,
        workspace: &Workspace,
        wraps_lines: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let NewRun {
            task,
            terminal,
            tests,
            icon,
        } = run;
        let project = workspace.project().downgrade();
        let workspace_handle = workspace.weak_handle();
        let is_test_run = tests.is_some();
        // There is only one answer to wait for, so everybody shares it.
        let exit = terminal
            .update(cx, |terminal, cx| terminal.wait_for_completed_task(cx))
            .shared();
        let console = cx.new(|cx| {
            TerminalView::new(
                terminal,
                workspace_handle.clone(),
                workspace.database_id(),
                project.clone(),
                window,
                cx,
            )
            // Tests get no input.
            .with_read_only(is_test_run)
        });
        console.update(cx, |console, cx| {
            console.set_show_workspace_actions(false, cx)
        });

        let mut subscriptions = vec![cx.subscribe(&console, |_, _, event: &ItemEvent, cx| {
            if *event == ItemEvent::CloseItem {
                cx.emit(RunViewEvent::CloseRequested);
            }
        })];
        let (results, events) = match tests {
            Some(tests) => {
                let results = cx.new(|cx| TestResults::new(tests.command.framework, cx));
                subscriptions.push(cx.subscribe_in(&results, window, Self::on_results_event));
                (Some(results), Some(tests.events))
            }
            None => (None, None),
        };
        let progress = cx.spawn({
            let exit = exit.clone();
            async move |this, cx| {
                if let Some(events) = events {
                    let mut events = events.ready_chunks(EVENT_BATCH);
                    while let Some(events) = events.next().await {
                        let events = events.into_iter().flatten().collect();
                        let is_open = this.update(cx, |this, cx| this.apply(events, cx));
                        if is_open.is_err() {
                            return;
                        }
                    }
                }
                let status = exit.await;
                this.update(cx, |this, cx| this.finish(status, cx)).ok();
            }
        });

        let views = cx.default_global::<RunViews>();
        views.0.retain(|view| view.upgrade().is_some());
        let this = cx.weak_entity();
        cx.default_global::<RunViews>().0.push(this);

        Self {
            task,
            icon,
            workspace: workspace_handle,
            project,
            console,
            results,
            test_console: None,
            state: RunState::Running,
            was_stopped: false,
            started_at: Instant::now(),
            exit,
            wraps_lines,
            console_scroll_handle: ScrollHandle::new(),
            _progress: progress,
            _subscriptions: subscriptions,
        }
    }

    pub fn task(&self) -> &SpawnInTerminal {
        &self.task
    }

    pub fn state(&self) -> RunState {
        self.state
    }

    pub fn is_running(&self) -> bool {
        self.state == RunState::Running
    }

    pub fn exit(&self) -> Shared<Task<Option<ExitStatus>>> {
        self.exit.clone()
    }

    /// The terminal of the program.
    pub fn console(&self) -> &Entity<TerminalView> {
        &self.console
    }

    pub fn results(&self) -> Option<&Entity<TestResults>> {
        self.results.as_ref()
    }

    pub fn wraps_lines(&self) -> bool {
        self.wraps_lines
    }

    fn has_failed_tests(&self, cx: &App) -> bool {
        self.results
            .as_ref()
            .is_some_and(|results| results.read(cx).counts().failed > 0)
    }

    fn apply(&mut self, events: Vec<TestEvent>, cx: &mut Context<Self>) {
        if let Some(results) = &self.results {
            results.update(cx, |results, cx| results.apply(events, cx));
        }
        cx.emit(RunViewEvent::StateChanged);
        cx.notify();
    }

    fn finish(&mut self, status: Option<ExitStatus>, cx: &mut Context<Self>) {
        self.state = if self.was_stopped {
            RunState::Stopped
        } else {
            RunState::Finished {
                code: status.and_then(|status| status.code()),
            }
        };
        if let Some(results) = &self.results {
            let elapsed = self.started_at.elapsed();
            results.update(cx, |results, cx| results.end(self.was_stopped, elapsed, cx));
        }
        cx.emit(RunViewEvent::StateChanged);
        cx.notify();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if !self.is_running() {
            return;
        }
        self.was_stopped = true;
        let terminal = self.console.read(cx).terminal().clone();
        terminal.update(cx, |terminal, _| terminal.kill_active_task());
        cx.notify();
    }

    fn on_results_event(
        &mut self,
        results: &Entity<TestResults>,
        event: &TestResultsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TestResultsEvent::ShownOutputChanged => {
                let output = results.read(cx).selected_output();
                self.show_output(output, window, cx);
            }
            TestResultsEvent::Open(target) => {
                let workspace = self.workspace.clone();
                let target = target.clone();
                let directory = self.task.cwd.clone();
                cx.spawn_in(window, async move |_, cx| {
                    if let Err(error) = open_test(&workspace, target, directory, cx).await {
                        workspace
                            .update(cx, |workspace, cx| {
                                show_notice(workspace, format!("{error:#}"), cx)
                            })
                            .log_err();
                    }
                })
                .detach();
            }
        }
    }

    /// Shows the output of one test, or that of the whole run.
    fn show_output(&mut self, output: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.shown_console().entity_id();
        match output {
            None => self.test_console = None,
            Some(output) => {
                let output = if output.is_empty() {
                    "This test has no output of its own.\n".to_string()
                } else {
                    output
                };
                let console = match &self.test_console {
                    Some(console) => console.clone(),
                    None => self.new_test_console(window, cx),
                };
                let directory = self.task.cwd.clone();
                let terminal = console.read(cx).terminal().clone();
                terminal.update(cx, |terminal, cx| {
                    terminal
                        .show_output(output.as_bytes(), directory, cx)
                        .log_err();
                });
                self.test_console = Some(console);
            }
        }
        if self.shown_console().entity_id() != previous {
            cx.emit(RunViewEvent::ConsoleChanged);
        }
        cx.notify();
    }

    fn new_test_console(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        let settings = TerminalSettings::get_global(cx).clone();
        let builder = TerminalBuilder::new_display_only(
            settings.cursor_shape,
            settings.alternate_scroll,
            settings.max_scroll_history_lines,
            window.window_handle().window_id().as_u64(),
            cx.background_executor(),
            PathStyle::local(),
        )
        .with_path_links(
            settings.path_hyperlink_regexes.clone(),
            Duration::from_millis(settings.path_hyperlink_timeout_ms),
        );
        let terminal = cx.new(|cx| builder.subscribe(cx));
        let workspace = self.workspace.clone();
        let project = self.project.clone();
        let console = cx.new(|cx| {
            TerminalView::new(terminal, workspace, None, project, window, cx).with_read_only(true)
        });
        console.update(cx, |console, cx| {
            console.set_show_workspace_actions(false, cx)
        });
        console
    }

    pub fn shown_console(&self) -> &Entity<TerminalView> {
        self.test_console.as_ref().unwrap_or(&self.console)
    }

    fn update_shown_terminal(&self, cx: &mut Context<Self>, update: impl FnOnce(&mut Terminal)) {
        let console = self.shown_console().clone();
        console.update(cx, |console, cx| {
            console.terminal().clone().update(cx, |terminal, cx| {
                update(terminal);
                cx.notify();
            });
            cx.notify();
        });
    }

    fn toggle_soft_wrap(&mut self, cx: &mut Context<Self>) {
        self.wraps_lines = !self.wraps_lines;
        self.console_scroll_handle
            .set_offset(gpui::Point::default());
        // The next run starts with the same choice.
        cx.emit(RunViewEvent::StateChanged);
        cx.notify();
    }

    fn scroll_to_end(&mut self, cx: &mut Context<Self>) {
        self.update_shown_terminal(cx, |terminal| terminal.scroll_to_bottom());
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.update_shown_terminal(cx, |terminal| terminal.clear());
    }

    fn status_text(&self, cx: &App) -> String {
        if let Some(results) = &self.results {
            let mut text = results.read(cx).summary();
            // Such as a build that failed before the first test.
            if let RunState::Finished { code: Some(code) } = self.state
                && code != 0
                && results.read(cx).state() != TestState::Failed
            {
                text.push_str(&format!(". Process finished with exit code {code}"));
            }
            return text;
        }
        match self.state {
            RunState::Running => "Running…".to_string(),
            RunState::Stopped => "Stopped".to_string(),
            RunState::Finished { code: Some(code) } => {
                format!("Process finished with exit code {code}")
            }
            RunState::Finished { code: None } => {
                "Process finished without an exit code".to_string()
            }
        }
    }

    /// The mark of the state for the tab, next to the icon of the configuration.
    fn state_mark(&self, cx: &App) -> (IconName, Color) {
        if let Some(results) = &self.results {
            let state = results.read(cx).state();
            // A test that failed is shown while the others still run.
            if state == TestState::Failed || self.state == (RunState::Finished { code: Some(0) }) {
                return state_icon(state);
            }
        }
        match self.state {
            RunState::Running => (IconName::PlayFilled, Color::Success),
            RunState::Finished { code: Some(0) } => (IconName::Check, Color::Success),
            RunState::Finished { .. } => (IconName::XCircle, Color::Error),
            RunState::Stopped => (IconName::Stop, Color::Muted),
        }
    }

    fn render_side_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let is_running = self.is_running();
        let is_test_run = self.results.is_some();
        let has_failed_tests = self.has_failed_tests(cx) && !is_running;
        toolbar_column(cx)
            .debug_selector(|| "run-toolbar".into())
            .border_r_1()
            .child(
                tool_button("rerun", IconName::Rerun, "Rerun", &Rerun)
                    .icon_color(Color::Success)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RunViewEvent::RerunRequested))),
            )
            .when(is_test_run, |this| {
                this.child(
                    tool_button(
                        "rerun-failed",
                        IconName::HistoryRerun,
                        "Rerun Failed Tests",
                        &RerunFailedTests,
                    )
                    .disabled(!has_failed_tests)
                    .on_click(
                        cx.listener(|_, _, _, cx| cx.emit(RunViewEvent::RerunFailedRequested)),
                    ),
                )
            })
            .child(
                tool_button("stop", IconName::Stop, "Stop", &StopRun)
                    .icon_color(if is_running {
                        Color::Error
                    } else {
                        Color::Disabled
                    })
                    .disabled(!is_running)
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            )
            .child(
                div()
                    .w_full()
                    .px(metrics.action_gap.rems())
                    .child(Divider::horizontal()),
            )
            .child(
                tool_button("close-run", IconName::Close, "Close Tab", &CloseRun)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RunViewEvent::CloseRequested))),
            )
    }

    fn render_console_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        toolbar_column(cx)
            .debug_selector(|| "run-console-toolbar".into())
            .border_l_1()
            .child(
                tool_button(
                    "soft-wrap",
                    IconName::TextWrap,
                    "Soft-Wrap",
                    &ToggleSoftWrap,
                )
                .toggle_state(self.wraps_lines)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_soft_wrap(cx))),
            )
            .child(
                tool_button(
                    "scroll-to-end",
                    IconName::Download,
                    "Scroll to the End",
                    &ScrollToEnd,
                )
                .on_click(cx.listener(|this, _, _, cx| this.scroll_to_end(cx))),
            )
            .child(
                tool_button("clear-output", IconName::Trash, "Clear All", &ClearOutput)
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
    }

    fn render_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let metrics = Metrics::get(cx);
        let (icon, color) = self.state_mark(cx);
        let progress = self.results.as_ref().map(|results| {
            let results = results.read(cx);
            let counts = results.counts();
            let color: Hsla = match results.state() {
                TestState::Failed => Color::Error.color(cx),
                TestState::Passed | TestState::Running => Color::Success.color(cx),
                TestState::Ignored | TestState::Unfinished => Color::Warning.color(cx),
            };
            ProgressBar::new(
                "test-progress",
                counts.finished() as f32,
                counts.expected.max(1) as f32,
                cx,
            )
            .fg_color(color)
        });
        v_flex()
            .flex_none()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .px(metrics.header_inset.rems())
                    .py(metrics.panel_toolbar_inset_y.rems())
                    .gap(metrics.row_icon_gap.rems())
                    .child(Icon::new(icon).size(IconSize::Small).color(color))
                    .child(
                        Label::new(self.status_text(cx))
                            .size(LabelSize::Small)
                            .single_line()
                            .truncate(),
                    ),
            )
            .children(progress)
            .into_any_element()
    }

    fn render_console(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let console = self.shown_console().clone();
        let cell_width = console
            .read(cx)
            .terminal()
            .read(cx)
            .last_content()
            .terminal_bounds
            .cell_width();
        let wraps_lines = self.wraps_lines;
        div()
            .id("run-console")
            .debug_selector(|| "run-console".into())
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .map(|this| {
                if wraps_lines {
                    this.child(console)
                } else {
                    // The wheel scrolls the output, and with Shift the lines.
                    this.overflow_x_scroll()
                        .restrict_scroll_to_axis()
                        .track_scroll(&self.console_scroll_handle)
                        .child(
                            div()
                                .h_full()
                                .flex_none()
                                .w(cell_width * UNWRAPPED_COLUMNS)
                                .child(console),
                        )
                }
            })
    }
}

fn toolbar_column(cx: &App) -> Div {
    let metrics = Metrics::get(cx);
    v_flex()
        .flex_none()
        .h_full()
        .items_center()
        .px(metrics.action_gap.rems())
        .py(metrics.panel_toolbar_inset_y.rems())
        .gap(metrics.action_gap.rems())
        .border_color(cx.theme().colors().border_variant)
}

fn tool_button(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    action: &dyn Action,
) -> IconButton {
    let action = action.boxed_clone();
    ToolWindowHeader::button(id, icon)
        .aria_label(label)
        .tab_index(0isize)
        .tooltip(move |_, cx| Tooltip::for_action(label, action.as_ref(), cx))
}

struct RunNotice;

pub(crate) fn show_notice(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<RunNotice>(), message),
        cx,
    );
}

impl Render for RunView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let results = self.results.clone();
        let border = cx.theme().colors().border_variant;
        h_flex()
            .id("run-view")
            .key_context("RunWindow")
            .size_full()
            .items_start()
            .overflow_hidden()
            .on_action(cx.listener(|_, _: &Rerun, _, cx| cx.emit(RunViewEvent::RerunRequested)))
            .on_action(cx.listener(|this, _: &RerunFailedTests, _, cx| {
                if this.has_failed_tests(cx) && !this.is_running() {
                    cx.emit(RunViewEvent::RerunFailedRequested);
                }
            }))
            .on_action(cx.listener(|this, _: &StopRun, _, cx| this.stop(cx)))
            .on_action(cx.listener(|_, _: &CloseRun, _, cx| cx.emit(RunViewEvent::CloseRequested)))
            .on_action(cx.listener(|this, _: &ToggleSoftWrap, _, cx| this.toggle_soft_wrap(cx)))
            .on_action(cx.listener(|this, _: &ScrollToEnd, _, cx| this.scroll_to_end(cx)))
            .on_action(cx.listener(|this, _: &ClearOutput, _, cx| this.clear(cx)))
            .when_some(self.results.clone(), |this, results| {
                let on_passed = results.clone();
                let on_ignored = results.clone();
                let on_next = results.clone();
                let on_previous = results;
                this.on_action(move |_: &TogglePassedTests, _, cx| {
                    on_passed.update(cx, |results, cx| results.toggle_passed(cx));
                })
                .on_action(move |_: &ToggleIgnoredTests, _, cx| {
                    on_ignored.update(cx, |results, cx| results.toggle_ignored(cx));
                })
                .on_action(move |_: &NextFailedTest, _, cx| {
                    on_next.update(cx, |results, cx| results.go_to_failed(true, cx));
                })
                .on_action(move |_: &PreviousFailedTest, _, cx| {
                    on_previous.update(cx, |results, cx| results.go_to_failed(false, cx));
                })
            })
            .child(self.render_side_toolbar(cx))
            .children(results.map(|results| {
                div()
                    .h_full()
                    .flex_none()
                    .w(relative(0.32))
                    .border_r_1()
                    .border_color(border)
                    .child(results)
            }))
            .child(
                v_flex()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .child(self.render_status(cx))
                    .child(self.render_console(cx)),
            )
            .child(self.render_console_toolbar(cx))
    }
}

impl Item for RunView {
    type Event = RunViewEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            RunViewEvent::StateChanged => f(ItemEvent::UpdateTab),
            RunViewEvent::CloseRequested => f(ItemEvent::CloseItem),
            RunViewEvent::ConsoleChanged
            | RunViewEvent::RerunRequested
            | RunViewEvent::RerunFailedRequested => {}
        }
    }

    fn closes_at_tab_limit(&self) -> bool {
        false
    }

    fn include_in_nav_history() -> bool {
        false
    }

    fn tab_content(&self, params: TabContentParams, _: &Window, cx: &App) -> AnyElement {
        let (icon, color) = self.state_mark(cx);
        h_flex()
            .gap(Metrics::get(cx).tab_gap.rems())
            .child(
                Icon::new(self.icon)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new(self.tab_content_text(0, cx))
                    .single_line()
                    .size(Metrics::get(cx).bar_label_size())
                    .color(params.text_color()),
            )
            .child(Icon::new(icon).size(IconSize::XSmall).color(color))
            .into_any_element()
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        truncate_and_trailoff(&self.task.full_label, MAX_TAB_TITLE_LENGTH).into()
    }

    fn tab_tooltip_content(&self, cx: &App) -> Option<TabTooltipContent> {
        let text = format!("{}\n{}", self.task.full_label, self.status_text(cx));
        Some(TabTooltipContent::Text(text.into()))
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(self.shown_console().clone()))
    }
}

#[cfg(test)]
impl RunView {
    pub fn status(&self, cx: &App) -> String {
        self.status_text(cx)
    }
}
