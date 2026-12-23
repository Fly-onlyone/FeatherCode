//! The parts Feather adds to the window around the workspace's panes and docks.

mod indent_indicator;
mod main_toolbar;
mod navigation_bar;
mod tool_window_stripe;
mod tool_window_tree;
mod zed_import;

use gpui::{App, AppContext as _};
use title_bar::TitleBar;
use workspace::Workspace;

pub use indent_indicator::IndentIndicator;
pub use main_toolbar::MainToolbar;
pub use navigation_bar::NavigationBar;
pub use tool_window_stripe::{StripeSide, ToolWindowStripe};
pub use tool_window_tree::{
    FileTree, FocusFilter, PreviewSelectedEntry, empty_state, file_label, file_row, filter_field,
    tree_row, tree_side_padding,
};

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        let left_stripe = cx.new(|cx| ToolWindowStripe::new(StripeSide::Left, workspace, cx));
        let right_stripe = cx.new(|cx| ToolWindowStripe::new(StripeSide::Right, workspace, cx));
        workspace.set_left_stripe(left_stripe.into(), cx);
        workspace.set_right_stripe(right_stripe.into(), cx);
        zed_import::init(workspace, cx);
    })
    .detach();

    // A title bar is built anew each time it is shown again, so the toolbar follows the title
    // bar and not the workspace. It also makes the order of the two `init` calls irrelevant.
    cx.observe_new(|title_bar: &mut TitleBar, _window, cx| {
        let workspace = title_bar.workspace();
        let project = title_bar.project().clone();
        let main_toolbar = cx.new(|cx| MainToolbar::new(workspace, project, cx));
        title_bar.set_main_toolbar(main_toolbar.into(), cx);
    })
    .detach();
}
