//! The title bar of a window that shows only some tabs of a project: which file and project, and the
//! button that puts the tabs back into the main window.

use gpui::{App, Entity, MouseButton, Subscription, WeakEntity, Window};
use title_bar::PlatformTitleBar;
use ui::{Metrics, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{Event, Workspace, feather_side_windows::DockTabs};

pub struct SideTitleBar {
    workspace: WeakEntity<Workspace>,
    platform_title_bar: Entity<PlatformTitleBar>,
    _subscription: Subscription,
}

impl SideTitleBar {
    pub fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&workspace, |_, _, event: &Event, cx| {
            if matches!(event, Event::ActiveItemChanged | Event::ItemRemoved { .. }) {
                cx.notify();
            }
        });
        Self {
            workspace: workspace.downgrade(),
            platform_title_bar: cx
                .new(|cx| PlatformTitleBar::new("side-title-bar", cx).without_system_window_tabs()),
            _subscription: subscription,
        }
    }

    fn title(&self, window: &Window, cx: &App) -> Option<(SharedString, SharedString)> {
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        if workspace.own_tool_window().is_some() {
            let title = workspace
                .own_tool_window_title(window, cx)
                .unwrap_or_default();
            return Some((title, workspace.side_window_project_name(cx)));
        }
        let file = workspace
            .active_item(cx)
            .map(|item| item.tab_content_text(0, cx))
            .unwrap_or_default();
        Some((file, workspace.side_window_project_name(cx)))
    }
}

impl Render for SideTitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let gap = metrics.toolbar_gap.rems();
        let size = metrics.bar_label_size();
        let (file, project) = self.title(window, cx).unwrap_or_default();
        let has_tool_window = self
            .workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).own_tool_window().is_some());
        let title = h_flex()
            .id("side-title")
            .min_w_0()
            .overflow_x_hidden()
            .gap(gap)
            .child(Label::new(file).size(size).truncate())
            .child(
                Label::new(project)
                    .size(size)
                    .color(Color::Muted)
                    .truncate(),
            )
            .into_any_element();
        let workspace = self.workspace.clone();
        let dock = h_flex()
            .flex_none()
            .pr(gap)
            // The bar moves the window with every press that is left to it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("dock-tabs", "Dock")
                    .label_size(size)
                    .tab_index(0isize)
                    .tooltip(Tooltip::for_action_title(
                        if has_tool_window {
                            "Dock this tool window in the main window"
                        } else {
                            "Move the tabs of this window to the main window"
                        },
                        &DockTabs,
                    ))
                    .on_click(move |_, window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.dock_tabs(&DockTabs, window, cx)
                            })
                            .log_err();
                    }),
            )
            .into_any_element();
        self.platform_title_bar.update(cx, |title_bar, _| {
            title_bar.set_children([title, dock]);
        });
        self.platform_title_bar.clone()
    }
}
