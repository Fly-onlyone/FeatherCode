//! The parts Feather adds to the window around the workspace's panes and docks.

mod tool_window_stripe;

use gpui::{App, AppContext as _};
use workspace::Workspace;

pub use tool_window_stripe::{StripeSide, ToolWindowStripe};

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        let left_stripe = cx.new(|cx| ToolWindowStripe::new(StripeSide::Left, workspace, cx));
        let right_stripe = cx.new(|cx| ToolWindowStripe::new(StripeSide::Right, workspace, cx));
        workspace.set_left_stripe(left_stripe.into(), cx);
        workspace.set_right_stripe(right_stripe.into(), cx);
    })
    .detach();
}
