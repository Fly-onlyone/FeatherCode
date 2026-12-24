//! Stop, as Ctrl+F2 and the toolbar do it in JetBrains IDEs: the one program that runs is stopped,
//! and when several run, the user says which.

use gpui::{App, Context, Entity, PromptButton, PromptLevel, TaskExt as _, Window, actions};
use project::{Project, debugger::session::Session};
use terminal::Terminal;
use util::ResultExt as _;
use workspace::Workspace;

use crate::main_toolbar::running_task_terminals;

actions!(
    feather_shell,
    [
        /// Stops the running program. When several run, asks which one.
        Stop,
    ]
);

enum Running {
    Task(Entity<Terminal>),
    Debug(Entity<Session>),
}

fn running_programs(workspace: &Workspace, cx: &App) -> Vec<(String, Running)> {
    let main = workspace.main_workspace();
    let main = main.as_ref().map_or(workspace, |main| main.read(cx));
    let mut running = running_task_terminals(main, cx)
        .into_iter()
        .filter_map(|terminal| {
            let label = terminal.read(cx).task()?.spawned_task.label.clone();
            Some((label, Running::Task(terminal)))
        })
        .collect::<Vec<_>>();
    let dap_store = workspace.project().read(cx).dap_store();
    // A session that another one started ends with it.
    running.extend(
        dap_store
            .read(cx)
            .sessions()
            .filter(|session| {
                let session = session.read(cx);
                !session.is_terminated() && session.parent_id(cx).is_none()
            })
            .map(|session| {
                let label = session
                    .read(cx)
                    .label()
                    .map_or_else(|| "Debug".to_string(), |label| label.to_string());
                (format!("{label} (debug)"), Running::Debug(session.clone()))
            }),
    );
    running
}

fn stop_program(project: &Entity<Project>, program: Running, cx: &mut App) {
    match program {
        Running::Task(terminal) => {
            terminal.update(cx, |terminal, _| terminal.kill_active_task());
        }
        Running::Debug(session) => {
            let session_id = session.read(cx).session_id();
            let dap_store = project.read(cx).dap_store();
            dap_store
                .update(cx, |dap_store, cx| {
                    dap_store.shutdown_session(session_id, cx)
                })
                .detach_and_log_err(cx);
        }
    }
}

fn stop(workspace: &mut Workspace, _: &Stop, window: &mut Window, cx: &mut Context<Workspace>) {
    let mut running = running_programs(workspace, cx);
    if running.len() <= 1 {
        if let Some((_, program)) = running.pop() {
            stop_program(workspace.project(), program, cx);
        }
        return;
    }

    let stop_all = running.len();
    let mut buttons = running
        .iter()
        .map(|(label, _)| PromptButton::new(label.clone()))
        .collect::<Vec<_>>();
    buttons.push(PromptButton::new("Stop All"));
    buttons.push(PromptButton::cancel("Cancel"));
    let answer = window.prompt(
        PromptLevel::Info,
        "Which one do you want to stop?",
        None,
        &buttons,
        cx,
    );
    cx.spawn_in(window, async move |workspace, cx| {
        // A dialog that goes away without an answer stops nothing.
        let Ok(chosen) = answer.await else {
            return;
        };
        workspace
            .update(cx, |workspace, cx| {
                let project = workspace.project().clone();
                for (index, (_, program)) in running.into_iter().enumerate() {
                    if chosen == index || chosen == stop_all {
                        stop_program(&project, program, cx);
                    }
                }
            })
            .log_err();
    })
    .detach();
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(stop);
}
