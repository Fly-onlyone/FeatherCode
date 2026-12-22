//! Run configurations: the files of JetBrains IDEs, what they start, and the list and the dialog
//! for them.

mod configuration_list;
mod dialog;
mod launch;
mod persistence;
mod runner;
mod store;
#[cfg(test)]
mod tests;

use gpui::{Action as _, App, Context, Entity, Window, actions};
use util::ResultExt as _;
use workspace::Workspace;

pub use configuration_list::ConfigurationList;
pub use dialog::RunConfigurationsDialog;
pub use runner::{Mode, run};
pub use store::{Change, ConfigurationId, Entry, Place, RunStore, Storage};

use configuration_list::ListMode;

actions!(
    feather_run,
    [
        /// Runs the selected run configuration.
        RunSelected,
        /// Debugs the selected run configuration.
        DebugSelected,
        /// Opens the list of run configurations to run or debug one of them.
        ToggleConfigurationList,
        /// Opens the dialog with all run configurations.
        EditConfigurations,
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        let project = workspace.project().clone();
        let store = RunStore::of_project(&project, cx);
        workspace.register_action({
            let store = store.clone();
            move |workspace, _: &RunSelected, window, cx| {
                run_selected(workspace, &store, Mode::Run, window, cx)
            }
        });
        workspace.register_action({
            let store = store.clone();
            move |workspace, _: &DebugSelected, window, cx| {
                run_selected(workspace, &store, Mode::Debug, window, cx)
            }
        });
        workspace.register_action({
            let store = store.clone();
            move |workspace, _: &ToggleConfigurationList, window, cx| {
                toggle_list(workspace, &store, window, cx)
            }
        });
        workspace.register_action({
            let store = store.clone();
            move |workspace, _: &EditConfigurations, window, cx| {
                RunConfigurationsDialog::toggle(workspace, &store, window, cx)
            }
        });
        cx.subscribe_self(move |_, event: &workspace::Event, cx| {
            if let workspace::Event::RunnableStarted(task) = event {
                store.update(cx, |store, cx| runner::remember_task(store, task, cx));
            }
        })
        .detach();
    })
    .detach();
}

/// Whether the selected configuration can be debugged.
pub fn can_debug_selected(store: &RunStore) -> bool {
    store
        .selected()
        .is_some_and(|entry| store::can_debug(store, entry))
}

fn run_selected(
    workspace: &mut Workspace,
    store: &Entity<RunStore>,
    mode: Mode,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !store.read(cx).is_supported(cx) {
        // A project on another machine keeps the way of upstream: the last task runs again.
        let action = match mode {
            Mode::Run => Some(zed_actions::Rerun::default().boxed_clone()),
            Mode::Debug => cx.build_action("debugger::Rerun", None).log_err(),
        };
        if let Some(action) = action {
            window.dispatch_action(action, cx);
        }
        return;
    }
    match store.read(cx).selected().map(|entry| entry.id.clone()) {
        Some(id) => run(workspace, store, &id, mode, window, cx),
        None => toggle_list(workspace, store, window, cx),
    }
}

fn toggle_list(
    workspace: &mut Workspace,
    store: &Entity<RunStore>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let store = store.clone();
    let workspace_handle = workspace.weak_handle();
    workspace.toggle_modal(window, cx, move |window, cx| {
        ConfigurationList::new(ListMode::Run, store, workspace_handle, window, cx)
    });
}
