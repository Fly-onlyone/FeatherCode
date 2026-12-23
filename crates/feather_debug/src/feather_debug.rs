//! The windows of the debugger as JetBrains IDEs have them: the Breakpoints dialog, Evaluate
//! Expression, Quick Evaluate and the full view of a long value. The Debug tool window itself is
//! part of `debugger_ui`, which also registers the actions, because it knows the session that the
//! user looks at.

mod breakpoints_dialog;
mod evaluate;
mod full_value;
pub mod function_breakpoints;
mod quick_evaluate;
mod source;
mod step_targets;
#[cfg(test)]
mod tests;
mod value_tree;

use dap::Capabilities;
use gpui::{App, Entity, actions};
use project::debugger::session::{Session, ThreadId};

pub use breakpoints_dialog::{BreakpointId, BreakpointsDialog};
pub use evaluate::EvaluateDialog;
pub use full_value::FullValueDialog;
pub use quick_evaluate::QuickEvaluatePopup;
pub use source::open_source;
pub use step_targets::StepTargetsDialog;
pub use value_tree::ValueTree;

actions!(
    feather_debug,
    [
        /// Opens the dialog with all breakpoints.
        ViewBreakpoints,
        /// Opens the window that evaluates an expression.
        EvaluateExpression,
        /// Shows the value of the selection or of the expression at the caret.
        QuickEvaluate,
        /// Opens the line at which the program stands.
        ShowExecutionPoint,
        /// Asks which call of the line to step into.
        SmartStepInto,
        /// Runs to the line of the caret and ignores all breakpoints on the way.
        ForceRunToCursor,
        /// Copies the selected value of a tree of values.
        CopyValue,
        /// Adds the expression in the field of the Debug window to the watches.
        AddExpressionToWatches,
        /// Shows the expression that was evaluated before this one.
        PreviousExpression,
        /// Shows the expression that was evaluated after this one.
        NextExpression,
        /// Moves the focus from the list of breakpoints to the properties.
        FocusProperties,
    ]
);

/// The session and the frame that the user looks at.
#[derive(Clone)]
pub struct DebugTarget {
    pub session: Entity<Session>,
    pub thread_id: Option<ThreadId>,
    /// `None` while the program runs.
    pub frame_id: Option<u64>,
}

impl DebugTarget {
    /// The frame to evaluate in now, which steps since this target was made can have changed.
    pub fn current_frame_id(&self, project: &Entity<project::Project>, cx: &App) -> Option<u64> {
        let session_id = self.session.read(cx).session_id();
        let breakpoint_store = project.read(cx).breakpoint_store();
        breakpoint_store
            .read(cx)
            .active_position()
            .filter(|frame| frame.session_id == session_id)
            .map(|frame| frame.stack_frame_id)
            .or(self.frame_id)
    }
}

/// What the adapter of a session can do with a breakpoint, and why not where it cannot. Without a
/// session nothing is known, so everything can be set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BreakpointSupport {
    pub condition: bool,
    pub hit_condition: bool,
    pub log_message: bool,
    pub function_breakpoints: bool,
}

impl BreakpointSupport {
    pub fn of(capabilities: Option<&Capabilities>) -> Self {
        let has = |flag: fn(&Capabilities) -> Option<bool>| {
            capabilities.is_none_or(|capabilities| flag(capabilities) == Some(true))
        };
        Self {
            condition: has(|capabilities| capabilities.supports_conditional_breakpoints),
            hit_condition: has(|capabilities| capabilities.supports_hit_conditional_breakpoints),
            log_message: has(|capabilities| capabilities.supports_log_points),
            function_breakpoints: has(|capabilities| capabilities.supports_function_breakpoints),
        }
    }
}

/// The reason that a control is disabled, for its tooltip and for the line below it.
pub const UNSUPPORTED_BY_ADAPTER: &str = "The debug adapter of this session cannot do this.";
