//! The Run window: a tab for each run, and the place where every run starts.

use crate::{
    ToggleFocus,
    parsers::TestOutputReader,
    run_view::{NewRun, Recorded, RunView, RunViewEvent, RunningTests, running_views, show_notice},
    run_window_settings::{RunWindowSettings, content_position},
    test_command::{Framework, detect, detect_script, is_plain_command, script_call},
    test_report::{HistoryEntry, history_folder, list_runs, read_report, readable_time, save_run},
    test_tree::{SortOrder, TestPath},
};
use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use feather_run::{Mode, RunStore};
use futures::{FutureExt as _, channel::mpsc};
use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, PathPromptOptions, Pixels, PromptLevel, Render, Subscription, Task, TaskExt as _,
    WeakEntity, Window,
};
use project::{Event as ProjectEvent, Project};
use settings::{Settings as _, SettingsStore};
use std::{
    path::PathBuf,
    process::ExitStatus,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use task::{RevealStrategy, Shell, ShellKind, SpawnInTerminal};
use terminal::OutputFilter;
use terminal_view::{TerminalView, terminal_panel::prepare_task_for_spawn};
use ui::{ToolWindowHeader, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    ActivePaneDecorator, Pane, PaneGroup, SplitDirection, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    feather_close_questions::MoreItemQuestions,
    item::ItemHandle,
    move_item, pane,
};

const PANEL_KEY: &str = "RunWindow";
/// How long a run may take to end before the next one starts anyway.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// A larger `package.json` is not read.
const MAX_PACKAGE_JSON_BYTES: u64 = 1024 * 1024;

pub struct RunPanel {
    focus_handle: FocusHandle,
    /// The groups of tabs that stand side by side.
    center: PaneGroup,
    /// The group that was used last, where a new run goes.
    active_pane: Entity<Pane>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    run_store: Entity<RunStore>,
    /// What the user chose last, for the next run.
    wraps_lines: bool,
    sort: SortOrder,
    /// The kept test runs of the project, the newest first.
    history: Vec<HistoryEntry>,
    _history_load: Task<()>,
    view_subscriptions: HashMap<EntityId, Subscription>,
    pane_subscriptions: HashMap<EntityId, [Subscription; 2]>,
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
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            // The history belongs to the first folder, which can come after the panel.
            cx.subscribe(&project, |this, _, event: &ProjectEvent, cx| {
                if matches!(event, ProjectEvent::WorktreeAdded(_)) {
                    this.refresh_history(cx);
                }
            }),
        ];
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            center: PaneGroup::new(pane.clone()),
            active_pane: pane.clone(),
            workspace: workspace.weak_handle(),
            project,
            run_store,
            wraps_lines: true,
            sort: SortOrder::default(),
            history: Vec::new(),
            _history_load: Task::ready(()),
            view_subscriptions: HashMap::default(),
            pane_subscriptions: HashMap::default(),
            _subscriptions: subscriptions,
        };
        this.watch_pane(&pane, window, cx);
        this.refresh_history(cx);
        this
    }

    fn watch_pane(&mut self, pane: &Entity<Pane>, window: &mut Window, cx: &mut Context<Self>) {
        let subscriptions = [
            cx.subscribe_in(pane, window, Self::on_pane_event),
            cx.observe(pane, |_, _, cx| cx.notify()),
        ];
        self.pane_subscriptions
            .insert(pane.entity_id(), subscriptions);
    }

    pub fn views(&self, cx: &App) -> Vec<Entity<RunView>> {
        self.center
            .panes()
            .into_iter()
            .flat_map(|pane| pane.read(cx).items_of_type::<RunView>())
            .collect()
    }

    fn pane_of(&self, view: EntityId, cx: &App) -> Option<Entity<Pane>> {
        self.center
            .panes()
            .into_iter()
            .find(|pane| pane.read(cx).items().any(|item| item.item_id() == view))
            .cloned()
    }

    /// How many tabs each group has.
    #[cfg(test)]
    pub(crate) fn group_sizes(&self, cx: &App) -> Vec<usize> {
        self.center
            .panes()
            .into_iter()
            .map(|pane| pane.read(cx).items_len())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    /// The terminals of the programs, for those who look after what the user has started.
    pub fn terminals(&self, cx: &App) -> Vec<Entity<TerminalView>> {
        self.views(cx)
            .iter()
            .map(|view| view.read(cx))
            .filter(|view| !view.is_recorded())
            .map(|view| view.console().clone())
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
            if let Some(pane) = self.pane_of(view.entity_id(), cx) {
                pane.update(cx, |pane, cx| {
                    pane.remove_item(view.entity_id(), false, false, window, cx);
                });
            }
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
        if view.read(cx).is_recorded() {
            return;
        }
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

    /// The tab that a new run of a task takes over: one with the same name that is not pinned, in
    /// the group that was used last before the others.
    fn reusable_view(
        &self,
        label: &str,
        cx: &App,
    ) -> Option<(Entity<Pane>, usize, Entity<RunView>)> {
        std::iter::once(&self.active_pane)
            .chain(self.center.panes())
            .find_map(|pane| {
                let pinned = pane.read(cx).pinned_count();
                pane.read(cx)
                    .items()
                    .enumerate()
                    .skip(pinned)
                    .filter_map(|(index, item)| Some((index, item.downcast::<RunView>()?)))
                    .find(|(_, view)| {
                        let view = view.read(cx);
                        !view.is_running() && !view.is_recorded() && view.task().full_label == label
                    })
                    .map(|(index, view)| (pane.clone(), index, view))
            })
    }

    /// Puts a new tab into its group, in place of `previous` when there is one.
    pub(crate) fn add_view(
        &mut self,
        view: Entity<RunView>,
        previous: Option<(Entity<Pane>, usize, Entity<RunView>)>,
        takes_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.subscribe_in(&view, window, Self::on_view_event);
        self.view_subscriptions
            .insert(view.entity_id(), subscription);
        view.update(cx, |view, cx| {
            view.set_history(self.history.clone(), cx);
            if let Some(results) = view.results() {
                let sort = self.sort;
                results.update(cx, |results, cx| results.set_sort(sort, cx));
            }
        });
        let pane = previous
            .as_ref()
            .map_or_else(|| self.active_pane.clone(), |(pane, _, _)| pane.clone());
        self.active_pane = pane.clone();
        pane.update(cx, |pane, cx| {
            pane.add_item(
                Box::new(view),
                false,
                takes_focus,
                previous.as_ref().map(|(_, index, _)| *index),
                window,
                cx,
            );
            if let Some((_, _, previous)) = &previous {
                pane.remove_item(previous.entity_id(), false, false, window, cx);
            }
        });
        cx.notify();
    }

    /// Moves the chosen tab of a group into a new one beside it.
    fn split(
        &mut self,
        pane: &Entity<Pane>,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = pane.read(cx);
        if source.items_len() < 2 {
            return;
        }
        let Some(item) = source.active_item() else {
            return;
        };
        let was_pinned = source
            .index_for_item(item.as_ref())
            .is_some_and(|index| index < source.pinned_count());
        let new_pane = new_pane(self.workspace.clone(), self.project.clone(), window, cx);
        self.watch_pane(&new_pane, window, cx);
        self.center.split(pane, &new_pane, direction);
        move_item(pane, &new_pane, item.item_id(), 0, true, window, cx);
        if was_pinned {
            new_pane.update(cx, |pane, _| pane.set_pinned_count(1));
        }
        self.active_pane = new_pane;
        cx.notify();
    }

    /// Puts the tabs of the group of a tab into another group, which ends this one.
    fn unsplit(&mut self, view: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.pane_of(view, cx) else {
            return;
        };
        let Some(target) = self
            .center
            .panes()
            .into_iter()
            .find(|pane| **pane != source)
            .cloned()
        else {
            return;
        };
        let items = source
            .read(cx)
            .items()
            .map(|item| item.item_id())
            .collect::<Vec<_>>();
        for item in items {
            let index = target.read(cx).items_len();
            move_item(&source, &target, item, index, item == view, window, cx);
        }
        self.active_pane = target;
        cx.notify();
    }

    /// Tells each tab whether it can move into a group of its own, and whether there are groups.
    fn update_split_state(&self, cx: &mut Context<Self>) {
        let panes = self.center.panes();
        let is_split = panes.len() > 1;
        for pane in panes {
            let views = pane.read(cx).items_of_type::<RunView>().collect::<Vec<_>>();
            let can_split = pane.read(cx).items_len() > 1;
            for view in views {
                view.update(cx, |view, cx| view.set_split(can_split, is_split, cx));
            }
        }
    }

    fn history_folder(&self, cx: &App) -> Option<PathBuf> {
        let project = self.project.read(cx);
        if !project.is_local() {
            return None;
        }
        let worktree = project.visible_worktrees(cx).next()?;
        Some(history_folder(&worktree.read(cx).abs_path()))
    }

    fn refresh_history(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.history_folder(cx) else {
            return;
        };
        let fs = self.project.read(cx).fs().clone();
        let runs = cx.background_spawn(async move { list_runs(fs.as_ref(), &folder).await });
        self._history_load = cx.spawn(async move |this, cx| {
            let Some(runs) = runs.await.log_err() else {
                return;
            };
            this.update(cx, |this, cx| {
                for view in this.views(cx) {
                    view.update(cx, |view, cx| view.set_history(runs.clone(), cx));
                }
                this.history = runs;
            })
            .log_err();
        });
    }

    fn keep_in_history(&mut self, view: &Entity<RunView>, cx: &mut Context<Self>) {
        let Some(folder) = self.history_folder(cx) else {
            return;
        };
        let Some(report) = view.read(cx).test_report(cx) else {
            return;
        };
        let fs = self.project.read(cx).fs().clone();
        let saving =
            cx.background_spawn(async move { save_run(fs.as_ref(), &folder, &report).await });
        let workspace = self.workspace.clone();
        cx.spawn(async move |this, cx| {
            if let Err(error) = saving.await {
                let message = format!("The test run was not kept in the history: {error:#}");
                workspace.update(cx, |workspace, cx| show_notice(workspace, message, cx))?;
            }
            this.update(cx, |this, cx| this.refresh_history(cx))
        })
        .detach_and_log_err(cx);
    }

    /// Asks for an XML file of test results and shows it in a new tab.
    pub(crate) fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            match chosen.await {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.update_in(cx, |this, window, cx| {
                            this.open_report(path, true, window, cx)
                        })?;
                    }
                }
                Ok(Err(error)) => {
                    let message = format!("The file dialog did not open: {error:#}");
                    workspace.update(cx, |workspace, cx| show_notice(workspace, message, cx))?;
                }
                Ok(Ok(None)) | Err(_) => {}
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Shows the results in a file: with `is_import` one that the user chose, else one of the
    /// history.
    pub(crate) fn open_report(
        &mut self,
        path: PathBuf,
        is_import: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fs = self.project.read(cx).fs().clone();
        let workspace = self.workspace.clone();
        let wraps_lines = self.wraps_lines;
        cx.spawn_in(window, async move |this, cx| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let report = cx
                .background_spawn(async move { read_report(fs.as_ref(), &path, is_import).await })
                .await;
            let report = match report {
                Ok(report) => report,
                Err(error) => {
                    let message = format!("{name} was not opened: {error:#}");
                    workspace.update(cx, |workspace, cx| show_notice(workspace, message, cx))?;
                    return anyhow::Ok(());
                }
            };
            let origin = if is_import {
                format!("Imported from {name}")
            } else {
                format!("Run of {}", readable_time(&report.started_at))
            };
            let recorded = Recorded {
                report,
                origin,
                is_from_elsewhere: is_import,
            };
            let view = workspace.update_in(cx, |workspace, window, cx| {
                let view =
                    cx.new(|cx| RunView::recorded(recorded, workspace, wraps_lines, window, cx));
                workspace.focus_panel::<RunPanel>(window, cx);
                view
            })?;
            this.update_in(cx, |this, window, cx| {
                this.add_view(view, None, true, window, cx)
            })?;
            Ok(())
        })
        .detach_and_log_err(cx);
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
                let Some(pane) = self.pane_of(view.entity_id(), cx) else {
                    return;
                };
                let is_active = pane
                    .read(cx)
                    .active_item()
                    .is_some_and(|item| item.item_id() == view.entity_id());
                if is_active {
                    let toolbar = pane.read(cx).toolbar().clone();
                    toolbar.update(cx, |toolbar, cx| {
                        toolbar.set_active_item(Some(view as &dyn ItemHandle), window, cx);
                    });
                }
            }
            RunViewEvent::StateChanged => {
                self.wraps_lines = view.read(cx).wraps_lines();
                cx.notify();
            }
            RunViewEvent::TestsFinished => self.keep_in_history(view, cx),
            RunViewEvent::ImportRequested => self.import(window, cx),
            RunViewEvent::OpenFromHistoryRequested(path) => {
                self.open_report(path.clone(), false, window, cx)
            }
            RunViewEvent::SortChanged(sort) => self.sort = *sort,
            RunViewEvent::UnsplitRequested => self.unsplit(view.entity_id(), window, cx),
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
                self.update_split_state(cx);
            }
            pane::Event::RemovedItem { item } => {
                // A tab that moved into another group stays.
                if self.pane_of(item.item_id(), cx).is_none() {
                    self.view_subscriptions.remove(&item.item_id());
                }
                self.update_split_state(cx);
                cx.notify();
            }
            pane::Event::Remove { focus_on_pane } => {
                if self.center.panes().len() > 1 {
                    let had_focus = pane.focus_handle(cx).contains_focused(window, cx);
                    if self.center.remove(pane).log_err() == Some(true) {
                        self.pane_subscriptions.remove(&pane.entity_id());
                    }
                    let next = focus_on_pane
                        .clone()
                        .filter(|next| self.center.panes().contains(&next))
                        .unwrap_or_else(|| self.center.first_pane());
                    if had_focus {
                        window.focus(&next.focus_handle(cx), cx);
                    }
                    self.active_pane = next;
                    self.update_split_state(cx);
                    cx.notify();
                } else {
                    pane.update(cx, |pane, cx| pane.set_zoomed(false, cx));
                    cx.emit(PanelEvent::Close);
                }
            }
            pane::Event::Split { direction, .. } => self.split(pane, *direction, window, cx),
            pane::Event::Focus => {
                self.active_pane = pane.clone();
                cx.notify();
            }
            pane::Event::ZoomIn => {
                self.zoom_panes(true, cx);
                cx.emit(PanelEvent::ZoomIn);
            }
            pane::Event::ZoomOut => {
                self.zoom_panes(false, cx);
                cx.emit(PanelEvent::ZoomOut);
            }
            _ => {}
        }
    }

    fn zoom_panes(&self, is_zoomed: bool, cx: &mut Context<Self>) {
        for pane in self.center.panes() {
            pane.update(cx, |pane, cx| pane.set_zoomed(is_zoomed, cx));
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

/// The command of a task with its arguments, as one line.
fn command_line(task: &SpawnInTerminal, kind: ShellKind) -> Option<String> {
    task.command.as_ref().map(|command| {
        task.args.iter().fold(command.clone(), |line, argument| {
            format!("{line} {}", kind.to_shell_variable(argument))
        })
    })
}

/// A file for the report of one run.
fn report_file() -> PathBuf {
    static NUMBER: AtomicUsize = AtomicUsize::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("feather-tests-{}-{number}.xml", std::process::id()))
}

/// With `script`, the text of the script of `package.json` that the task starts.
pub(crate) fn prepare(
    task: &SpawnInTerminal,
    shell: Shell,
    is_windows: bool,
    reads_tests: bool,
    only: &[TestPath],
    script: Option<&str>,
) -> Result<PreparedRun> {
    let kind = shell.shell_kind(is_windows);
    let mut prepared = task.clone();
    let line = command_line(task, kind);
    let mut command = line.as_deref().filter(|_| reads_tests).and_then(|line| {
        script
            .and_then(|script| detect_script(line, script))
            .or_else(|| detect(line))
    });
    if let Some(command) = &mut command
        && command.framework == Framework::BunTest
    {
        command.set_report_file(&report_file());
    }
    let mut shown_line = None;
    // The command line as the first line of the output.
    let shows_command = task.show_command;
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
        if let Some(option) = command.node_options() {
            let options = prepared
                .env
                .get("NODE_OPTIONS")
                .cloned()
                .or_else(|| std::env::var("NODE_OPTIONS").ok())
                .filter(|options| !options.is_empty())
                .map_or_else(
                    || option.to_string(),
                    |options| format!("{options} {option}"),
                );
            prepared.env.insert("NODE_OPTIONS".to_string(), options);
        }
        shown_line = Some(selected.as_ref().unwrap_or(command).reporting_line(kind));
    } else if !only.is_empty() {
        bail!("The tests of this command cannot be run one by one.");
    } else if line.as_deref().is_some_and(is_plain_command) {
        shown_line = line.clone();
    }
    if let Some(line) = &shown_line {
        prepared.command = Some(with_exit_code(line, kind));
        prepared.args.clear();
    }
    let first_line = shown_line.clone().or(line).filter(|_| shows_command);
    // The output of a test run goes through Feather, which writes the line itself. That of another
    // run comes from a pseudoterminal, so the shell has to write it, before the command.
    if command.is_none()
        && let Some(first_line) = &first_line
        && let Some(print) = print_line(first_line, &task.shell, kind)
        && let Some(command_text) = &prepared.command
    {
        prepared.command = Some(format!("{print}{command_text}"));
    }
    let mut prepared = prepare_task_for_spawn(&prepared, &shell, is_windows);
    if let Some(line) = shown_line {
        prepared.command_label = line;
    }
    // The Run window says how the run ended in its own words.
    prepared.show_summary = false;
    prepared.show_command = false;
    let (filter, tests) = match command {
        Some(command) => {
            let (sender, events) = mpsc::unbounded();
            let mut reader = TestOutputReader::new(command.framework);
            let mut first_line = first_line.map(|line| muted_line(&line));
            let filter: OutputFilter = Box::new(move |bytes: &[u8]| {
                let mut events = Vec::new();
                let mut shown = reader.read(bytes, &mut events);
                if let Some(mut first_line) = first_line.take() {
                    first_line.append(&mut shown);
                    shown = first_line;
                }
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

fn muted_line(line: &str) -> Vec<u8> {
    let line = terminal::strip_ansi_text(line.replace("\r\n", "\n").as_bytes());
    format!("\x1b[90m{line}\x1b[0m\n").into_bytes()
}

/// What makes a shell write `line` in gray before it runs what follows. `None` for a shell whose
/// language is another one, and for a program that only stands where a shell does.
fn print_line(line: &str, shell: &Shell, kind: ShellKind) -> Option<String> {
    let program = match shell {
        Shell::System => None,
        Shell::Program(program) | Shell::WithArguments { program, .. } => Some(
            program
                .rsplit(['/', '\\'])
                .next()?
                .trim_end_matches(".exe")
                .to_ascii_lowercase(),
        ),
    };
    if let Some(program) = program
        && !matches!(
            program.as_str(),
            "powershell" | "pwsh" | "bash" | "sh" | "zsh"
        )
    {
        return None;
    }
    let line = line.replace("\r\n", "\n");
    match kind {
        ShellKind::PowerShell | ShellKind::Pwsh => {
            // PowerShell takes the typographic marks for quotes as well.
            let literal = line
                .replace(['\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'], "'")
                .replace('\'', "''");
            Some(format!(
                "Write-Host -ForegroundColor DarkGray '{literal}'; "
            ))
        }
        ShellKind::Posix => Some(format!(
            "printf '\\033[90m%s\\033[0m\\n' '{}'\n",
            line.replace('\'', "'\\''")
        )),
        _ => None,
    }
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

/// The text of the script of `package.json` that a task starts, when it starts one.
async fn script_of(
    project: &Entity<Project>,
    task: &SpawnInTerminal,
    cx: &mut AsyncWindowContext,
) -> Option<String> {
    let call = script_call(&command_line(task, ShellKind::Posix)?)?;
    let file = task.cwd.as_ref()?.join("package.json");
    let fs = project.read_with(cx, |project, _| {
        project.is_local().then(|| project.fs().clone())
    })?;
    let metadata = fs.metadata(&file).await.log_err()??;
    if metadata.len > MAX_PACKAGE_JSON_BYTES {
        return None;
    }
    let text = fs.load(&file).await.log_err()?;
    // A file that is no JSON leaves the plain console, and npm says what is wrong with it.
    let package = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    package
        .get("scripts")?
        .get(&call.script)?
        .as_str()
        .map(str::to_string)
}

/// Starts the program and shows its tab.
async fn start(
    panel: &WeakEntity<RunPanel>,
    task: SpawnInTerminal,
    only: Vec<TestPath>,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<RunView>> {
    let (project, workspace) = panel.read_with(cx, |panel, _| {
        (panel.project.clone(), panel.workspace.clone())
    })?;
    let script = script_of(&project, &task, cx).await;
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
        let run = prepare(
            &task,
            shell,
            is_windows,
            project.is_local(),
            &only,
            script.as_deref(),
        )?;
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
    let (view, takes_focus) = workspace.update_in(cx, |workspace, window, cx| {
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
        (view, takes_focus)
    })?;
    panel.update_in(cx, |panel, window, cx| {
        panel.add_view(view.clone(), previous, takes_focus, window, cx);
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self
            .center
            .panes()
            .into_iter()
            .all(|pane| pane.read(cx).items_len() == 0);
        let content = if is_empty {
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
            self.center
                .render(
                    None,
                    None,
                    &ActivePaneDecorator::new(&self.active_pane, &self.workspace),
                    window,
                    cx,
                )
                .into_any_element()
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
            Some(wrap) => wrap(div(), self.active_pane.clone()),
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
        if self.active_pane.read(cx).items_len() == 0 {
            self.focus_handle.clone()
        } else {
            self.active_pane.focus_handle(cx)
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
        self.active_pane.read(cx).is_zoomed()
    }

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom_panes(zoomed, cx);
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
        Some(self.active_pane.clone())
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
