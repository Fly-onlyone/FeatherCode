use std::{cell::RefCell, rc::Rc};

use acp_thread::{AcpThread, ThreadStatus};
use collections::HashSet;
use feather_efficiency::{LanguageServerProcess, WorkSnapshot};
use feather_run_window::RunPanel;
use gpui::{App, Entity, EntityId, WeakEntity};
use project::Project;
use terminal::TaskStatus;
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
#[cfg(windows)]
use util::ResultExt as _;
use workspace::MultiWorkspace;

pub fn init(cx: &mut App) {
    // Before the first window is made, which is what it covers.
    #[cfg(windows)]
    feather_efficiency::keep_windows_drawing().log_err();

    let agent_threads = Rc::new(RefCell::new(Vec::<WeakEntity<AcpThread>>::new()));
    cx.observe_new({
        let agent_threads = agent_threads.clone();
        move |_: &mut AcpThread, _, cx| {
            let mut agent_threads = agent_threads.borrow_mut();
            agent_threads.retain(|thread| thread.upgrade().is_some());
            agent_threads.push(cx.weak_entity());
        }
    })
    .detach();

    cx.observe_new(|_: &mut MultiWorkspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        cx.observe_window_activation(window, |_, window, cx| {
            feather_efficiency::window_activation_changed(window.is_window_active(), cx);
        })
        .detach();
    })
    .detach();

    cx.on_window_closed(|cx, _| feather_efficiency::window_activation_changed(false, cx))
        .detach();

    feather_efficiency::init(move |cx| work_snapshot(&agent_threads.borrow(), cx), cx);
}

fn work_snapshot(agent_threads: &[WeakEntity<AcpThread>], cx: &App) -> WorkSnapshot {
    let agent_turn = agent_threads
        .iter()
        .filter_map(WeakEntity::upgrade)
        .any(|thread| thread.read(cx).status() == ThreadStatus::Generating);
    let mut snapshot = WorkSnapshot {
        agent_turn,
        ..WorkSnapshot::default()
    };

    let mut seen_projects = HashSet::<EntityId>::default();
    let mut projects = Vec::<Entity<Project>>::new();
    // Only terminals in the terminal panel, the Run window and the editor panes belong to the user;
    // the terminals of an agent's tool calls live in the agent's thread.
    let mut user_terminals = Vec::<Entity<TerminalView>>::new();
    for window in cx.windows() {
        let Some(window) = window.downcast::<MultiWorkspace>() else {
            continue;
        };
        let Ok(multi_workspace) = window.read(cx) else {
            continue;
        };
        for workspace in multi_workspace.workspaces() {
            let workspace = workspace.read(cx);
            let project = workspace.project();
            if seen_projects.insert(project.entity_id()) {
                projects.push(project.clone());
            }
            user_terminals.extend(workspace.items_of_type::<TerminalView>(cx));
            if let Some(terminal_panel) = workspace.panel::<TerminalPanel>(cx) {
                for pane in terminal_panel.read(cx).panes() {
                    user_terminals.extend(pane.read(cx).items_of_type::<TerminalView>());
                }
            }
            if let Some(run_panel) = workspace.panel::<RunPanel>(cx) {
                user_terminals.extend(run_panel.read(cx).terminals(cx));
            }
        }
    }

    let mut seen_terminals = HashSet::<EntityId>::default();
    let mut shell_process_ids = Vec::new();
    for terminal_view in user_terminals {
        let terminal = terminal_view.read(cx).terminal();
        if !seen_terminals.insert(terminal.entity_id()) {
            continue;
        }
        let terminal = terminal.read(cx);
        match terminal.task() {
            Some(task) => {
                if task.status == TaskStatus::Running {
                    snapshot.running_task = true;
                }
            }
            None => {
                if let Some(process_id) = terminal.pid() {
                    shell_process_ids.push(process_id.as_u32());
                }
            }
        }
    }
    snapshot.terminal_command =
        !snapshot.running_task && feather_efficiency::any_process_has_children(&shell_process_ids);

    for project in projects {
        let project = project.read(cx);
        if project
            .dap_store()
            .read(cx)
            .sessions()
            .any(|session| !session.read(cx).is_terminated())
        {
            snapshot.debug_session = true;
        }
        for (_, status) in project.language_server_statuses(cx) {
            let has_pending_work = !status.pending_work.is_empty();
            snapshot.language_server_work |= has_pending_work;
            if let Some(process_id) = status.process_id {
                snapshot.language_servers.push(LanguageServerProcess {
                    process_id,
                    has_pending_work,
                });
            }
        }
    }
    snapshot
}
