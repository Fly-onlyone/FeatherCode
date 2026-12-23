//! The Run window: a tab for each run, and the place where every run starts.

use crate::{
    ToggleFocus,
    parsers::TestOutputReader,
    run_view::{NewRun, RunView, RunViewEvent, RunningTests, running_views, show_notice},
    run_window_settings::{RunWindowSettings, content_position},
    test_command::{detect, is_plain_command},
    test_tree::TestPath,
};
use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use feather_run::{Mode, RunStore};
use futures::{FutureExt as _, channel::mpsc};
use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, Pixels, PromptLevel, Render, Subscription, Task, TaskExt as _, WeakEntity, Window,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use std::{process::ExitStatus, time::Duration};
use task::{RevealStrategy, Shell, ShellKind, SpawnInTerminal};
use terminal::OutputFilter;
use terminal_view::{TerminalView, terminal_panel::prepare_task_for_spawn};
use ui::{ToolWindowHeader, Tooltip, prelude::*};
use workspace::{
    Pane, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    feather_close_questions::MoreItemQuestions,
    item::ItemHandle,
    pane,
};

const PANEL_KEY: &str = "RunWindow";
/// How long a run may take to end before the next one starts anyway.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

pub struct RunPanel {
    focus_handle: FocusHandle,
    pane: Entity<Pane>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    run_store: Entity<RunStore>,
    /// What the user chose last, for the next run.
    wraps_lines: bool,
    view_subscriptions: HashMap<EntityId, Subscription>,
    _subscriptions: Vec<Subscription>,
}

/// How a run that is on already is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Restart {
    /// Ends it only when the user agrees.
    Ask,
    /// The user has just asked for it.
    Now,
}

pub(crate) fn init(cx: &mut App) {
    cx.default_global::<MoreItemQuestions>()
        .0
        .push(ask_before_closing);
}

/// The runs among `items` end with their tabs.
fn ask_before_closing(items: &[EntityId], window: &mut Window, cx: &mut App) -> Option<Task<bool>> {
    let names = running_views(cx)
        .into_iter()
        .filter(|view| items.contains(&view.entity_id()))
        .map(|view| view.read(cx).task().full_label.clone())
        .collect::<Vec<_>>();
    let message = match names.as_slice() {
        [] => return None,
        [name] => format!("“{name}” is still running."),
        _ => format!("{} runs are still running.", names.len()),
    };
    let detail = match names.as_slice() {
        [_] => "Closing its tab ends it.".to_string(),
        _ => format!("Closing their tabs ends them:\n{}", names.join("\n")),
    };
    let answer = window.prompt(
        PromptLevel::Warning,
        &message,
        Some(&detail),
        &["Terminate", "Cancel"],
        cx,
    );
    Some(window.spawn(cx, async move |_| answer.await == Ok(0)))
}

struct RunProvider(Entity<RunPanel>);

impl workspace::TerminalProvider for RunProvider {
    fn spawn(
        &self,
        task: SpawnInTerminal,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Option<Result<ExitStatus>>> {
        let restart = if task.allow_concurrent_runs {
            Restart::Now
        } else {
            Restart::Ask
        };
        self.0.update(cx, |panel, cx| {
            panel.run(task, Vec::new(), restart, window, cx)
        })
    }
}

impl RunPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            let panel = cx.new(|cx| Self::new(workspace, window, cx));
            workspace.set_run_provider(RunProvider(panel.clone()));
            panel
        })
    }

    pub fn new(workspace: &Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = workspace.project().clone();
        let run_store = RunStore::of_project(&project, cx);
        let pane = new_pane(workspace.weak_handle(), project.clone(), window, cx);
        let subscriptions = vec![
            cx.subscribe_in(&pane, window, Self::on_pane_event),
            cx.observe(&pane, |_, _, cx| cx.notify()),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        ];
        Self {
            focus_handle: cx.focus_handle(),
            pane,
            workspace: workspace.weak_handle(),
            project,
            run_store,
            wraps_lines: true,
            view_subscriptions: HashMap::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn views(&self, cx: &App) -> Vec<Entity<RunView>> {
        self.pane.read(cx).items_of_type::<RunView>().collect()
    }

    /// The terminals of the programs, for those who look after what the user has started.
    pub fn terminals(&self, cx: &App) -> Vec<Entity<TerminalView>> {
        self.views(cx)
            .iter()
            .map(|view| view.read(cx).console().clone())
            .collect()
    }

    /// Whether a run with this name goes on.
    pub fn is_running(&self, label: &str, cx: &App) -> bool {
        !self.running(label, cx).is_empty()
    }

    fn running(&self, label: &str, cx: &App) -> Vec<Entity<RunView>> {
        self.views(cx)
            .into_iter()
            .filter(|view| {
                let view = view.read(cx);
                view.is_running() && view.task().full_label == label
            })
            .collect()
    }

    /// Ends all runs and closes their tabs without a question, because the window goes away.
    pub fn end_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for view in self.views(cx) {
            view.update(cx, |view, cx| view.stop(cx));
            self.view_subscriptions.remove(&view.entity_id());
            self.pane.update(cx, |pane, cx| {
                pane.remove_item(view.entity_id(), false, false, window, cx);
            });
        }
    }

    /// Runs the configuration with this name anew. What runs of it ends first.
    pub fn stop_and_run(
        &mut self,
        id: feather_run::ConfigurationId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = self.run_store.clone();
        let label = store
            .read(cx)
            .entry(&id)
            .map(|entry| store.read(cx).label(entry));
        let running = label.map_or_else(Vec::new, |label| self.running(&label, cx));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            stop(&running, cx).await;
            workspace.update_in(cx, |workspace, window, cx| {
                feather_run::run(workspace, &store, &id, Mode::Run, window, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    fn rerun(&mut self, view: &Entity<RunView>, window: &mut Window, cx: &mut Context<Self>) {
        let task = view.read(cx).task().clone();
        // The settings of a configuration can have changed since, and steps can come before it.
        if feather_run::is_configuration_task(&task.id) {
            let store = self.run_store.read(cx);
            let id = store
                .entries()
                .find(|entry| store.label(entry) == task.full_label)
                .map(|entry| entry.id.clone());
            if let Some(id) = id {
                self.stop_and_run(id, window, cx);
                return;
            }
        }
        self.run_again(task, Vec::new(), window, cx);
    }

    fn rerun_failed(
        &mut self,
        view: &Entity<RunView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (task, failed) = {
            let view = view.read(cx);
            let failed = view
                .results()
                .map(|results| results.read(cx).failed_tests())
                .unwrap_or_default();
            (view.task().clone(), failed)
        };
        if !failed.is_empty() {
            self.run_again(task, failed, window, cx);
        }
    }

    fn run_again(
        &mut self,
        task: SpawnInTerminal,
        only: Vec<TestPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let save = task.save;
        cx.spawn_in(window, async move |this, cx| {
            Workspace::save_for_task(&workspace, save, cx).await;
            let run = this.update_in(cx, |this, window, cx| {
                this.run(task, only, Restart::Now, window, cx)
            })?;
            if let Some(Err(error)) = run.await {
                workspace.update(cx, |workspace, cx| {
                    show_notice(workspace, format!("{error:#}"), cx)
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Starts a task in a tab and waits for its end. Gives `None` when the user would rather keep
    /// what runs. With `only`, a test run is limited to these tests.
    fn run(
        &mut self,
        task: SpawnInTerminal,
        only: Vec<TestPath>,
        restart: Restart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Result<ExitStatus>>> {
        let may_run_twice = task.allow_concurrent_runs && task.use_new_terminal;
        let running = if may_run_twice {
            Vec::new()
        } else {
            self.running(&task.full_label, cx)
        };
        cx.spawn_in(window, async move |panel, cx| {
            if !running.is_empty() {
                if restart == Restart::Ask && !may_stop(&task.full_label, running.len(), cx).await {
                    return None;
                }
                stop(&running, cx).await;
            }
            let view = match start(&panel, task, only, cx).await {
                Ok(view) => view,
                Err(error) => return Some(Err(error)),
            };
            let exit = view.read_with(cx, |view, _| view.exit());
            // The view goes away with its tab, and the program with it.
            drop(view);
            exit.await.map(Ok)
        })
    }

    /// The tab that a new run of a task takes over: one with the same name that is not pinned.
    fn reusable_view(&self, label: &str, cx: &App) -> Option<(usize, Entity<RunView>)> {
        let pane = self.pane.read(cx);
        let pinned = pane.pinned_count();
        pane.items()
            .enumerate()
            .skip(pinned)
            .filter_map(|(index, item)| Some((index, item.downcast::<RunView>()?)))
            .find(|(_, view)| {
                let view = view.read(cx);
                !view.is_running() && view.task().full_label == label
            })
    }

    fn icon(&self, task: &SpawnInTerminal, is_test_run: bool, cx: &App) -> IconName {
        let store = self.run_store.read(cx);
        store
            .entries()
            .find(|entry| store.label(entry) == task.full_label)
            .map(feather_run::kind_icon_name)
            .unwrap_or(if is_test_run {
                IconName::Check
            } else {
                IconName::Terminal
            })
    }

    fn on_view_event(
        &mut self,
        view: &Entity<RunView>,
        event: &RunViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RunViewEvent::RerunRequested => self.rerun(view, window, cx),
            RunViewEvent::RerunFailedRequested => self.rerun_failed(view, window, cx),
            RunViewEvent::ConsoleChanged => {
                let is_active = self
                    .pane
                    .read(cx)
                    .active_item()
                    .is_some_and(|item| item.item_id() == view.entity_id());
                if is_active {
                    let toolbar = self.pane.read(cx).toolbar().clone();
                    toolbar.update(cx, |toolbar, cx| {
                        toolbar.set_active_item(Some(view as &dyn ItemHandle), window, cx);
                    });
                }
            }
            RunViewEvent::StateChanged => {
                self.wraps_lines = view.read(cx).wraps_lines();
                cx.notify();
            }
            RunViewEvent::CloseRequested => {}
        }
    }

    fn on_pane_event(
        &mut self,
        pane: &Entity<Pane>,
        event: &pane::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            pane::Event::AddItem { item } => {
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        item.added_to_pane(workspace, pane.clone(), window, cx);
                    });
                }
            }
            pane::Event::RemovedItem { item } => {
                self.view_subscriptions.remove(&item.item_id());
                cx.notify();
            }
            pane::Event::Remove { .. } => {
                pane.update(cx, |pane, cx| pane.set_zoomed(false, cx));
                cx.emit(PanelEvent::Close);
            }
            pane::Event::ZoomIn => {
                pane.update(cx, |pane, cx| pane.set_zoomed(true, cx));
                cx.emit(PanelEvent::ZoomIn);
            }
            pane::Event::ZoomOut => {
                pane.update(cx, |pane, cx| pane.set_zoomed(false, cx));
                cx.emit(PanelEvent::ZoomOut);
            }
            _ => {}
        }
    }
}

fn new_pane(
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    window: &mut Window,
    cx: &mut Context<RunPanel>,
) -> Entity<Pane> {
    cx.new(|cx| {
        let mut pane = Pane::new(
            workspace,
            project.clone(),
            Default::default(),
            // Nothing can be dropped here.
            Some(std::sync::Arc::new(|_, _, _| false)),
            feather_run::ToggleConfigurationList.boxed_clone(),
            false,
            window,
            cx,
        );
        pane.display_nav_history_buttons(None);
        pane.set_should_display_tab_bar(|_, _| true);
        pane.set_zoom_out_on_close(false);
        pane.set_can_split(Some(std::sync::Arc::new(|_, _, _, _| false)));
        pane.set_render_tab_bar_buttons(cx, |_, _, _| (None, None));
        let toolbar = pane.toolbar().clone();
        if let Some(callbacks) = cx.try_global::<workspace::PaneSearchBarCallbacks>() {
            let languages = Some(project.read(cx).languages().clone());
            (callbacks.setup_search_bar)(languages, &toolbar, window, cx);
        }
        pane
    })
}

async fn may_stop(label: &str, count: usize, cx: &mut AsyncWindowContext) -> bool {
    let detail = match count {
        1 => "Would you like to stop the running one?".to_string(),
        _ => format!("Would you like to stop {count} running instances?"),
    };
    let answer = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Warning,
            &format!("“{label}” is not allowed to run in parallel."),
            Some(&detail),
            &["Stop and Rerun", "Cancel"],
            cx,
        )
    });
    match answer {
        Ok(answer) => answer.await == Ok(0),
        Err(_) => false,
    }
}

async fn stop(views: &[Entity<RunView>], cx: &mut AsyncWindowContext) {
    for view in views {
        let exit = view.update(cx, |view, cx| {
            view.stop(cx);
            view.exit()
        });
        let timeout = cx.background_executor().timer(STOP_TIMEOUT);
        futures::select_biased! {
            _ = exit.fuse() => {}
            _ = timeout.fuse() => log::warn!("a run did not end in time"),
        }
    }
}

/// The task as the shell gets it, and what reads its output.
pub(crate) struct PreparedRun {
    pub task: SpawnInTerminal,
    pub filter: Option<OutputFilter>,
    pub tests: Option<RunningTests>,
}

pub(crate) fn prepare(
    task: &SpawnInTerminal,
    shell: Shell,
    is_windows: bool,
    reads_tests: bool,
    only: &[TestPath],
) -> Result<PreparedRun> {
    let kind = shell.shell_kind(is_windows);
    let mut prepared = task.clone();
    let line = task.command.as_ref().map(|command| {
        task.args.iter().fold(command.clone(), |line, argument| {
            format!("{line} {}", kind.to_shell_variable(argument))
        })
    });
    let command = line.as_deref().filter(|_| reads_tests).and_then(detect);
    let mut shown_line = None;
    if let Some(command) = &command {
        let selected = if only.is_empty() {
            None
        } else {
            Some(
                command
                    .for_tests(only, kind)
                    .context("The failed tests have names that this shell cannot take.")?,
            )
        };
        for (name, value) in command.environment() {
            prepared
                .env
                .entry(name.to_string())
                .or_insert_with(|| value.to_string());
        }
        shown_line = Some(selected.as_ref().unwrap_or(command).reporting_line(kind));
    } else if !only.is_empty() {
        bail!("The tests of this command cannot be run one by one.");
    } else if line.as_deref().is_some_and(is_plain_command) {
        shown_line = line;
    }
    if let Some(line) = &shown_line {
        prepared.command = Some(with_exit_code(line, kind));
        prepared.args.clear();
    }
    let mut prepared = prepare_task_for_spawn(&prepared, &shell, is_windows);
    if let Some(line) = shown_line {
        prepared.command_label = line;
    }
    let (filter, tests) = match command {
        Some(command) => {
            let (sender, events) = mpsc::unbounded();
            let mut reader = TestOutputReader::new(command.framework);
            let filter: OutputFilter = Box::new(move |bytes: &[u8]| {
                let mut events = Vec::new();
                let shown = reader.read(bytes, &mut events);
                if !events.is_empty() {
                    // Nobody listens anymore when the tab is closed.
                    sender.unbounded_send(events).ok();
                }
                shown
            });
            (Some(filter), Some(RunningTests { command, events }))
        }
        None => (None, None),
    };
    Ok(PreparedRun {
        task: prepared,
        filter,
        tests,
    })
}

/// PowerShell ends with 1 whatever the program ended with, so the Run window would show the wrong
/// code.
pub(crate) fn with_exit_code(line: &str, kind: ShellKind) -> String {
    match kind {
        ShellKind::PowerShell | ShellKind::Pwsh => format!(
            "{line}; $feather_ok = $?; if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; \
             if (-not $feather_ok) {{ exit 1 }}"
        ),
        _ => line.to_string(),
    }
}

/// Starts the program and shows its tab.
async fn start(
    panel: &WeakEntity<RunPanel>,
    task: SpawnInTerminal,
    only: Vec<TestPath>,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<RunView>> {
    let (project, workspace, pane) = panel.read_with(cx, |panel, _| {
        (
            panel.project.clone(),
            panel.workspace.clone(),
            panel.pane.clone(),
        )
    })?;
    let (terminal, tests) = project.update(cx, |project, cx| {
        if project.is_via_collab() {
            bail!("cannot spawn tasks as a guest");
        }
        if !project.supports_terminal(cx) {
            bail!("terminal not yet supported for remote projects");
        }
        let remote_shell = project
            .remote_client()
            .and_then(|client| client.read(cx).shell());
        let shell = match remote_shell {
            Some(shell) if task.shell == Shell::System => Shell::Program(shell),
            _ => task.shell.clone(),
        };
        let is_windows = project.path_style(cx).is_windows();
        // On another machine a program needs the terminal, so tests there keep the plain console.
        let run = prepare(&task, shell, is_windows, project.is_local(), &only)?;
        let terminal = project.create_filtered_terminal_task(run.task, run.filter, cx);
        anyhow::Ok((terminal, run.tests))
    })?;
    let terminal = terminal.await?;

    let (icon, wraps_lines, previous) = panel.read_with(cx, |panel, cx| {
        (
            panel.icon(&task, tests.is_some(), cx),
            panel.wraps_lines,
            panel.reusable_view(&task.full_label, cx),
        )
    })?;
    let reveal = task.reveal;
    let run = NewRun {
        task,
        terminal,
        tests,
        icon,
    };
    let view = workspace.update_in(cx, |workspace, window, cx| {
        let view = cx.new(|cx| RunView::new(run, workspace, wraps_lines, window, cx));
        let takes_focus =
            reveal == RevealStrategy::Always && !workspace.has_active_modal(window, cx);
        match reveal {
            RevealStrategy::Always if takes_focus => {
                workspace.focus_panel::<RunPanel>(window, cx);
            }
            RevealStrategy::Always | RevealStrategy::NoFocus => {
                workspace.open_panel::<RunPanel>(window, cx);
            }
            RevealStrategy::Never => {}
        }
        pane.update(cx, |pane, cx| {
            pane.add_item(
                Box::new(view.clone()),
                false,
                takes_focus,
                previous.as_ref().map(|(index, _)| *index),
                window,
                cx,
            );
            if let Some((_, previous)) = &previous {
                pane.remove_item(previous.entity_id(), false, false, window, cx);
            }
        });
        view
    })?;
    panel.update_in(cx, |panel, window, cx| {
        let subscription = cx.subscribe_in(&view, window, RunPanel::on_view_event);
        panel
            .view_subscriptions
            .insert(view.entity_id(), subscription);
        cx.notify();
    })?;
    Ok(view)
}

impl EventEmitter<PanelEvent> for RunPanel {}

impl Focusable for RunPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RunPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.pane.read(cx).items_len() == 0 {
            v_flex()
                .size_full()
                .child(ToolWindowHeader::new("run-window-header").title("Run"))
                .child(
                    v_flex().flex_1().items_center().justify_center().child(
                        Label::new(
                            "Run a configuration, a test or a task. Its output appears here.",
                        )
                        .color(Color::Muted),
                    ),
                )
                .into_any_element()
        } else {
            self.pane.clone().into_any_element()
        };
        let content = v_flex().size_full().relative().child(content).child(
            // Over the end of the tab bar, whose own buttons can be switched off.
            h_flex()
                .absolute()
                .top_0()
                .right_1()
                .h(ToolWindowHeader::height(cx))
                .child(
                    ToolWindowHeader::button("hide-run-window", IconName::Dash)
                        .aria_label("Hide")
                        .tooltip(|_, cx| {
                            Tooltip::for_action("Hide", &workspace::CloseActiveDock, cx)
                        })
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::Close))),
                ),
        );
        let search_actions = cx
            .try_global::<workspace::PaneSearchBarCallbacks>()
            .map(|callbacks| callbacks.wrap_div_with_search_actions);
        let root = match search_actions {
            Some(wrap) => wrap(div(), self.pane.clone()),
            None => div(),
        };
        root.id("run-panel")
            .key_context(PANEL_KEY)
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .child(content)
    }
}

impl Panel for RunPanel {
    fn persistent_name() -> &'static str {
        "Run Window"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        if self.pane.read(cx).items_len() == 0 {
            self.focus_handle.clone()
        } else {
            self.pane.focus_handle(cx)
        }
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        RunWindowSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            settings.run_window.get_or_insert_default().dock = Some(content_position(position));
        });
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        let settings = RunWindowSettings::get_global(cx);
        match self.position(window, cx) {
            DockPosition::Left | DockPosition::Right => settings.default_width,
            DockPosition::Bottom => settings.default_height,
        }
    }

    fn is_zoomed(&self, _: &Window, cx: &App) -> bool {
        self.pane.read(cx).is_zoomed()
    }

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.pane.update(cx, |pane, cx| pane.set_zoomed(zoomed, cx));
        cx.notify();
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        RunWindowSettings::get_global(cx)
            .button
            .then_some(IconName::PlayOutlined)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Run")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn pane(&self) -> Option<Entity<Pane>> {
        Some(self.pane.clone())
    }

    fn activation_priority(&self) -> u32 {
        20
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.run_window.get_or_insert_default().button = Some(false);
        }))
    }
}
