//! Run configurations: the files of JetBrains IDEs, what they start, and the list and the dialog
//! for them.

mod configuration_list;
mod context;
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

pub use configuration_list::{ConfigurationList, kind_icon_name};
pub use context::{can_run_file, current_file, file_entries, save_temporary};
pub use dialog::RunConfigurationsDialog;
pub use launch::cargo_filter_position;
pub use runner::{Mode, debug_again, is_configuration_task, run, was_debugged};
pub use store::{Change, ConfigurationId, Entry, Place, RunStore, Storage};

use configuration_list::ListMode;
use editor::RunnableAction;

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
        /// Runs what is at the caret, or the current file.
        RunContext,
        /// Debugs what is at the caret, or the current file.
        DebugContext,
        /// Opens the settings with which what is at the caret, or the current file, would run.
        ModifyContext,
        /// Opens “Modify options” in the dialog with the run configurations.
        ModifyOptions,
    ]
);

pub fn init(cx: &mut App) {
    context::init(cx);
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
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
        workspace.register_action(|workspace, _: &RunContext, window, cx| {
            context::use_context(workspace, RunnableAction::Run, window, cx)
        });
        workspace.register_action(|workspace, _: &DebugContext, window, cx| {
            context::use_context(workspace, RunnableAction::Debug, window, cx)
        });
        workspace.register_action(|workspace, _: &ModifyContext, window, cx| {
            context::use_context(workspace, RunnableAction::Modify, window, cx)
        });
        cx.subscribe_self(move |_, event: &workspace::Event, cx| {
            if let workspace::Event::RunnableStarted(task) = event {
                store.update(cx, |store, cx| runner::remember_task(store, task, cx));
            }
        })
        .detach();
        if let Some(window) = window {
            let this = cx.entity();
            cx.subscribe_in(
                &this,
                window,
                |workspace, _, event: &workspace::Event, window, cx| {
                    if let workspace::Event::ModifyRunnable(task) = event {
                        context::modify_task(workspace, task, window, cx);
                    }
                },
            )
            .detach();
        }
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
        None if store.read(cx).uses_current_file() => {
            // The file is remembered as a configuration, which must not become the chosen one.
            store.update(cx, |store, cx| store.select_current_file(cx));
            let action = match mode {
                Mode::Run => RunnableAction::Run,
                Mode::Debug => RunnableAction::Debug,
            };
            context::use_current_file(workspace, action, false, window, cx);
        }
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
