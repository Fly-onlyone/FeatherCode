//! The Run tool window: a tab for each run with its output and its state, and for a run of tests the
//! tree of them.

mod find_test;
mod parsers;
mod run_panel;
mod run_view;
mod run_window_settings;
mod test_command;
mod test_report;
mod test_results;
mod test_tree;
#[cfg(test)]
mod tests;

use gpui::{App, actions};
use workspace::Workspace;

pub use run_panel::RunPanel;
pub use run_view::{RunState, RunView};

actions!(
    feather_run_window,
    [
        /// Opens the Run window and moves the focus into it, or back.
        ToggleFocus,
        /// Runs again what the chosen tab ran.
        Rerun,
        /// Runs only the tests that failed again.
        RerunFailedTests,
        /// Stops the run of the chosen tab.
        StopRun,
        /// Closes the tab of the run.
        CloseRun,
        /// Wraps the long lines of the output, or shows them on one line.
        ToggleSoftWrap,
        /// Scrolls to the end of the output.
        ScrollToEnd,
        /// Clears the output.
        ClearOutput,
        /// Shows or hides the tests that passed.
        TogglePassedTests,
        /// Shows or hides the tests that were ignored.
        ToggleIgnoredTests,
        /// Goes to the next test that failed.
        NextFailedTest,
        /// Goes to the previous test that failed.
        PreviousFailedTest,
        /// Goes to the file and line that the output names before the last one.
        UpStackTrace,
        /// Goes to the next file and line that the output names.
        DownStackTrace,
        /// Holds the output as it is while the program runs on, or shows all of it again.
        PauseOutput,
        /// Puts the tabs of this group back together with those of another one.
        Unsplit,
        /// Shows the test results of an XML file.
        ImportTests,
    ]
);

pub fn init(cx: &mut App) {
    // A side window has no Run window.
    workspace::feather_side_windows::pass_on::<ImportTests>(cx);
    run_panel::init(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<RunPanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &ImportTests, window, cx| {
            if let Some(panel) = workspace.panel::<RunPanel>(cx) {
                panel.update(cx, |panel, cx| panel.import(window, cx));
            }
        });
    })
    .detach();
}
