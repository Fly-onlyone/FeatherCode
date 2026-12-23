//! Feather: the menu of the run icon in the gutter, and running what is at the caret. The names and
//! their order are those of JetBrains IDEs.

use crate::{
    Editor,
    display_map::{DisplayPoint, DisplayRow},
    mouse_context_menu::MouseContextMenu,
    runnables::{ResolvedTasks, RunnableTaskStatus, RunnableTasks},
};
use gpui::{
    App, Context, Entity, Global, Pixels, Point as WindowPoint, Task, TaskExt as _, Window,
};
use language::{Buffer, BufferRow, BufferSnapshot};
use multi_buffer::{BufferOffset, MultiBufferRow};
use project::TaskSourceKind;
use std::sync::Arc;
use task::{DebugScenario, ResolvedTask, TaskContext};
use text::{Bias, BufferId, Point, ToOffset as _};
use ui::{ContextMenu, SharedString};

const MAX_NAME_LENGTH: usize = 40;

/// Whether a file can run as a whole, by its path with `/`. The crate of the run configurations sets
/// it, so that the editor knows nothing about them.
pub struct RunnableFiles(pub fn(&str) -> bool);

impl Global for RunnableFiles {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnableAction {
    Run,
    Debug,
    /// Opens the settings that the run would have.
    Modify,
}

/// What a runnable can do once its variables are known.
struct ReadyRunnable {
    name: SharedString,
    source: TaskSourceKind,
    task: ResolvedTask,
    debug: Option<DebugScenario>,
}

struct RunnablePlace {
    buffer: Entity<Buffer>,
    row: BufferRow,
    tasks: Arc<RunnableTasks>,
}

/// The name of what a runnable stands at: the name of a function, or the title of a test in quotes.
fn runnable_name(snapshot: &BufferSnapshot, row: BufferRow, column: u32) -> Option<String> {
    let start = snapshot.clip_point(Point::new(row, column), Bias::Left);
    let end = Point::new(start.row, snapshot.line_len(start.row));
    let rest = snapshot.text_for_range(start..end).collect::<String>();
    let quote = snapshot
        .reversed_chars_at(start)
        .next()
        .filter(|character| matches!(character, '"' | '\'' | '`'));
    let name = match quote {
        Some(quote) => rest.split(quote).next()?.to_string(),
        None => rest
            .chars()
            .take_while(|character| character.is_alphanumeric() || *character == '_')
            .collect(),
    };
    let name = name.trim();
    (!name.is_empty()).then(|| util::truncate_and_trailoff(name, MAX_NAME_LENGTH))
}

impl Editor {
    /// Opens the menu of the run icon: Run, Debug and Modify Run Configuration.
    pub(crate) fn open_run_menu(
        &mut self,
        row: DisplayRow,
        position: WindowPoint<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.snapshot(window, cx);
        let point = DisplayPoint::new(row, 0).to_point(&snapshot);
        let Some((buffer_id, buffer_row)) = snapshot
            .buffer_snapshot()
            .buffer_line_for_row(MultiBufferRow(point.row))
            .map(|(buffer, range)| (buffer.remote_id(), range.start.row))
        else {
            return;
        };
        let Some(place) = self.runnable_place(buffer_id, buffer_row, cx) else {
            return;
        };
        let source = snapshot
            .buffer_snapshot()
            .anchor_before(Point::new(point.row, 0));
        let ready = self.ready_runnables(&place, cx);
        cx.spawn_in(window, async move |editor, cx| {
            let (runnables, context) = ready.await;
            if runnables.is_empty() {
                return anyhow::Ok(());
            }
            editor.update_in(cx, |editor, window, cx| {
                let menu = run_menu(&place, runnables, context, window, cx);
                editor.mouse_context_menu =
                    MouseContextMenu::pinned_to_editor(editor, source, position, menu, window, cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn runnable_place(
        &self,
        buffer_id: BufferId,
        row: BufferRow,
        cx: &App,
    ) -> Option<RunnablePlace> {
        Some(RunnablePlace {
            buffer: self.buffer().read(cx).buffer(buffer_id)?,
            row,
            tasks: Arc::new(self.runnables.runnables((buffer_id, row))?.clone()),
        })
    }

    /// The smallest runnable around the caret.
    fn runnable_at_caret(&self, cx: &App) -> Option<RunnablePlace> {
        let snapshot = self.buffer().read(cx).snapshot(cx);
        let (anchor, buffer) =
            snapshot.anchor_to_buffer_anchor(self.selections.newest_anchor().head())?;
        let offset = BufferOffset(anchor.to_offset(buffer));
        let row = self
            .runnables
            .innermost_row_around(buffer.remote_id(), offset)?;
        self.runnable_place(buffer.remote_id(), row, cx)
    }

    /// The name for “Run '…'” when there is something to run at the caret.
    pub fn runnable_name_at_caret(&self, cx: &App) -> Option<String> {
        let place = self.runnable_at_caret(cx)?;
        runnable_name(
            &place.buffer.read(cx).snapshot(),
            place.row,
            place.tasks.column,
        )
        .or_else(|| Some(place.tasks.templates.first()?.1.label.clone()))
    }

    /// Runs, debugs or offers to change what is at the caret. `false` when there is nothing.
    pub fn use_runnable_at_caret(
        &mut self,
        action: RunnableAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(place) = self.runnable_at_caret(cx) else {
            return false;
        };
        let ready = self.ready_runnables(&place, cx);
        cx.spawn_in(window, async move |editor, cx| {
            let (runnables, context) = ready.await;
            editor
                .update_in(cx, |editor, window, cx| {
                    let runnable = runnables.into_iter().find(|runnable| {
                        action != RunnableAction::Debug || runnable.debug.is_some()
                    });
                    match runnable {
                        Some(runnable) => {
                            editor.use_runnable(action, &place, &runnable, &context, window, cx)
                        }
                        None => editor.say_nothing_runs(action, cx),
                    }
                })
                .ok();
        })
        .detach();
        true
    }

    fn say_nothing_runs(&self, action: RunnableAction, cx: &mut Context<Self>) {
        let message = match action {
            RunnableAction::Debug => "Feather has no debugger for this.",
            RunnableAction::Run | RunnableAction::Modify => {
                "What is at the caret cannot run, because its task is incomplete."
            }
        };
        if let Some(workspace) = self.workspace() {
            workspace.update(cx, |workspace, cx| {
                struct NothingRuns;
                workspace.show_toast(
                    workspace::Toast::new(
                        workspace::notifications::NotificationId::unique::<NothingRuns>(),
                        message,
                    ),
                    cx,
                );
            });
        }
    }

    fn ready_runnables(
        &mut self,
        place: &RunnablePlace,
        cx: &mut Context<Self>,
    ) -> Task<(Vec<ReadyRunnable>, TaskContext)> {
        let Some(project) = self.project.clone() else {
            return Task::ready((Vec::new(), TaskContext::default()));
        };
        let context =
            Self::build_tasks_context(&project, &place.buffer, place.row, &place.tasks, cx);
        let tasks = place.tasks.clone();
        let buffer = place.buffer.clone();
        let name = runnable_name(&buffer.read(cx).snapshot(), place.row, tasks.column);
        cx.spawn(async move |editor, cx| {
            let context = match context.await {
                Ok(context) => context.unwrap_or_default(),
                Err(error) => {
                    log::error!("the variables of a task are not known: {error:#}");
                    return (Vec::new(), TaskContext::default());
                }
            };
            let resolved = tasks.resolve(&context).collect::<Vec<_>>();
            let is_only_one = resolved.len() == 1;
            let mut runnables = Vec::new();
            for (source, task) in resolved {
                let single = Some(ResolvedTasks {
                    templates: smallvec::smallvec![(source.clone(), task.clone())],
                    position: tasks.offset,
                });
                let scenarios = editor
                    .update(cx, |editor, cx| {
                        editor.debug_scenarios(&single, &buffer, cx)
                    })
                    .unwrap_or_else(|_| Task::ready(Vec::new()));
                let debug = scenarios.await.into_iter().next();
                let name = name
                    .clone()
                    .filter(|_| is_only_one)
                    .unwrap_or_else(|| task.display_label().to_string());
                runnables.push(ReadyRunnable {
                    name: name.into(),
                    source,
                    task,
                    debug,
                });
            }
            (runnables, context)
        })
    }

    fn use_runnable(
        &mut self,
        action: RunnableAction,
        place: &RunnablePlace,
        runnable: &ReadyRunnable,
        context: &TaskContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace() else {
            return;
        };
        match action {
            RunnableAction::Run => {
                let buffer_id = place.buffer.read(cx).remote_id();
                let row = place.row;
                self.set_runnable_task_status(buffer_id, row, RunnableTaskStatus::Running, cx);
                let editor = cx.weak_entity();
                let source = runnable.source.clone();
                let task = runnable.task.clone();
                workspace.update(cx, |workspace, cx| {
                    cx.emit(workspace::Event::RunnableStarted(Box::new(task.clone())));
                    workspace.schedule_resolved_task_with_completion(
                        source,
                        task,
                        false,
                        move |result, cx| {
                            // The editor can be closed by now.
                            editor
                                .update(cx, |editor, cx| {
                                    editor.set_runnable_task_status(
                                        buffer_id,
                                        row,
                                        RunnableTaskStatus::from(result),
                                        cx,
                                    );
                                })
                                .ok();
                        },
                        window,
                        cx,
                    );
                });
            }
            RunnableAction::Debug => {
                if let Some(scenario) = runnable.debug.clone() {
                    let context = context.clone();
                    let buffer = place.buffer.clone();
                    workspace.update(cx, |workspace, cx| {
                        workspace.start_debug_session(
                            scenario,
                            context.into(),
                            Some(buffer),
                            None,
                            window,
                            cx,
                        );
                    });
                }
            }
            RunnableAction::Modify => {
                let task = runnable.task.clone();
                workspace.update(cx, |_, cx| {
                    cx.emit(workspace::Event::ModifyRunnable(Box::new(task)));
                });
            }
        }
    }
}

fn run_menu(
    place: &RunnablePlace,
    runnables: Vec<ReadyRunnable>,
    context: TaskContext,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> Entity<ContextMenu> {
    let editor = cx.weak_entity();
    let place = Arc::new(RunnablePlace {
        buffer: place.buffer.clone(),
        row: place.row,
        tasks: place.tasks.clone(),
    });
    let runnables = runnables.into_iter().map(Arc::new).collect::<Vec<_>>();
    let context = Arc::new(context);
    let run_action = cx.build_action("feather_run::RunContext", None).ok();
    let debug_action = cx.build_action("feather_run::DebugContext", None).ok();
    ContextMenu::build(window, cx, move |mut menu, _, _| {
        let handler = |action: RunnableAction, runnable: &Arc<ReadyRunnable>| {
            let editor = editor.clone();
            let place = place.clone();
            let runnable = runnable.clone();
            let context = context.clone();
            move |window: &mut Window, cx: &mut App| {
                editor
                    .update(cx, |editor, cx| {
                        editor.use_runnable(action, &place, &runnable, &context, window, cx)
                    })
                    .ok();
            }
        };
        for (index, runnable) in runnables.iter().enumerate() {
            // The chord runs the first one.
            let shown = |action: &Option<Box<dyn gpui::Action>>| {
                action
                    .as_ref()
                    .filter(|_| index == 0)
                    .map(|action| action.boxed_clone())
            };
            menu = menu.entry(
                format!("Run '{}'", runnable.name),
                shown(&run_action),
                handler(RunnableAction::Run, runnable),
            );
            if runnable.debug.is_some() {
                menu = menu.entry(
                    format!("Debug '{}'", runnable.name),
                    shown(&debug_action),
                    handler(RunnableAction::Debug, runnable),
                );
            }
        }
        if let Some(first) = runnables.first() {
            menu = menu.separator().entry(
                "Modify Run Configuration…",
                None,
                handler(RunnableAction::Modify, first),
            );
        }
        menu
    })
}

/// The entries for the menu of the editor: what runs at the caret, or the file. They are missing when
/// the actions of the run configurations are, as in a test of the editor alone.
pub(crate) fn add_run_entries(menu: ContextMenu, editor: &Editor, cx: &App) -> ContextMenu {
    let file_name = || {
        let can_run = cx.try_global::<RunnableFiles>()?.0;
        let buffer = editor.buffer().read(cx).as_singleton()?;
        let file = buffer.read(cx).file()?;
        can_run(file.path().as_unix_str()).then(|| file.file_name(cx).to_string())
    };
    let Some(name) = editor.runnable_name_at_caret(cx).or_else(file_name) else {
        return menu;
    };
    let actions = [
        ("Run", "feather_run::RunContext"),
        ("Debug", "feather_run::DebugContext"),
        ("Modify", "feather_run::ModifyContext"),
    ]
    .map(|(label, action)| (label, cx.build_action(action, None).ok()));
    let mut menu = menu;
    let mut has_entries = false;
    for (label, action) in actions {
        let Some(action) = action else {
            continue;
        };
        has_entries = true;
        menu = match label {
            "Modify" => menu.action("Modify Run Configuration…", action),
            _ => menu.action(format!("{label} '{name}'"), action),
        };
    }
    if has_entries { menu.separator() } else { menu }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};

    #[gpui::test]
    fn names_a_runnable_as_the_code_does(cx: &mut TestAppContext) {
        let buffer = cx.new(|cx| {
            Buffer::local(
                "async fn works_well() {}\nit('adds 1', () => {})\n/// ```\n",
                cx,
            )
        });
        let snapshot = buffer.read_with(cx, |buffer, _| buffer.snapshot());
        assert_eq!(
            runnable_name(&snapshot, 0, 9),
            Some("works_well".to_string())
        );
        assert_eq!(runnable_name(&snapshot, 1, 4), Some("adds 1".to_string()));
        assert_eq!(runnable_name(&snapshot, 2, 0), None);
        assert_eq!(runnable_name(&snapshot, 9, 9), None);
    }
}
