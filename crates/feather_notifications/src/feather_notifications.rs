//! The Notifications tool window of a JetBrains IDE: every balloon and toast of this window,
//! with its time and its actions, until the user clears it.

use chrono::{DateTime, Local};
use gpui::{
    Action, AsyncWindowContext, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    ScrollHandle, Subscription, WeakEntity, actions,
};
use ui::{ToolWindowHeader, Tooltip, WithScrollbar as _, prelude::*};
use workspace::{
    LoggedNotification, NotificationLog, NotificationSeverity, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    tool_window_actions,
};

actions!(
    feather_notifications,
    [
        /// Open or leave the Notifications tool window.
        ToggleFocus,
        /// Remove the events from the Notifications tool window.
        ClearAll
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<NotificationsPanel>(window, cx);
        });
        let workspace_id = cx.entity_id();
        cx.on_release(move |_, cx| NotificationLog::forget(workspace_id, cx))
            .detach();
    })
    .detach();
}

pub struct NotificationsPanel {
    workspace: EntityId,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    is_active: bool,
    _log_subscription: Subscription,
}

impl NotificationsPanel {
    fn new(workspace: EntityId, cx: &mut Context<Self>) -> Self {
        let log_subscription = cx.observe_global::<NotificationLog>(|this, cx| {
            // What arrives while the list is on the screen is read.
            if this.is_active {
                NotificationLog::mark_read(this.workspace, cx);
            }
            cx.notify();
        });
        Self {
            workspace,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            is_active: false,
            _log_subscription: log_subscription,
        }
    }

    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, _, cx| {
            // In a window of its own it lists what the main window was told.
            let workspace = workspace.editor_workspace(cx).entity_id();
            cx.new(|cx| Self::new(workspace, cx))
        })
    }

    fn render_entry(&self, entry: LoggedNotification, cx: &mut Context<Self>) -> AnyElement {
        let LoggedNotification {
            id, time, record, ..
        } = entry;
        let (icon, color) = match record.severity {
            NotificationSeverity::Information => (IconName::Info, Color::Muted),
            NotificationSeverity::Warning => (IconName::Warning, Color::Warning),
            NotificationSeverity::Error => (IconName::XCircle, Color::Error),
        };
        let time = DateTime::<Local>::from(time);
        let time = if time.date_naive() == Local::now().date_naive() {
            time.format("%H:%M").to_string()
        } else {
            time.format("%b %-d, %H:%M").to_string()
        };
        let is_suggestion = record.is_suggestion;
        let (heading, text) = match record.title {
            Some(title) => (title, Some(record.text)),
            None => (record.text, None),
        };
        let actions = record
            .actions
            .into_iter()
            .enumerate()
            .map(|(index, action)| {
                let run = action.run;
                Button::new(
                    SharedString::from(format!("notification-{id}-action-{index}")),
                    action.label,
                )
                .label_size(LabelSize::Small)
                .color(Color::Accent)
                .tab_index(0isize)
                .on_click(move |_, window, cx| {
                    run(window, cx);
                    // An offer that was taken up is over.
                    if is_suggestion {
                        NotificationLog::remove(id, cx);
                    }
                })
            })
            .collect::<Vec<_>>();

        h_flex()
            .id(("notification", id as usize))
            .items_start()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(Icon::new(icon).color(color).size(IconSize::Small))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(Label::new(heading).size(LabelSize::Small))
                    .children(
                        text.map(|text| {
                            Label::new(text).size(LabelSize::Small).color(Color::Muted)
                        }),
                    )
                    .when(!actions.is_empty(), |this| {
                        this.child(h_flex().flex_wrap().gap_1().children(actions))
                    })
                    .child(Label::new(time).size(LabelSize::XSmall).color(Color::Muted)),
            )
            .child(
                IconButton::new(
                    SharedString::from(format!("remove-notification-{id}")),
                    IconName::Close,
                )
                .icon_size(IconSize::XSmall)
                .tab_index(0isize)
                .aria_label("Remove")
                .tooltip(Tooltip::text("Remove"))
                .on_click(move |_, _, cx| NotificationLog::remove(id, cx)),
            )
            .into_any_element()
    }

    fn clear_events(&mut self, _: &ClearAll, _: &mut Window, cx: &mut Context<Self>) {
        NotificationLog::clear(self.workspace, false, cx);
    }

    fn render_section_title(title: &'static str) -> Div {
        h_flex()
            .justify_between()
            .px_3()
            .pt_2()
            .pb_1()
            .child(Label::new(title).size(LabelSize::Small).color(Color::Muted))
    }
}

impl Render for NotificationsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (suggestions, events): (Vec<_>, Vec<_>) = NotificationLog::entries(self.workspace, cx)
            .into_iter()
            .partition(|entry| entry.record.is_suggestion);
        let is_empty = suggestions.is_empty() && events.is_empty();
        let mut rows: Vec<AnyElement> = Vec::new();
        if !suggestions.is_empty() {
            rows.push(Self::render_section_title("Suggestions").into_any_element());
            for entry in suggestions {
                rows.push(self.render_entry(entry, cx));
            }
        }
        if !events.is_empty() {
            rows.push(
                Self::render_section_title("Timeline")
                    .child(
                        Button::new("clear-all-notifications", "Clear all")
                            .label_size(LabelSize::Small)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_events(&ClearAll, window, cx)
                            })),
                    )
                    .into_any_element(),
            );
            for entry in events {
                rows.push(self.render_entry(entry, cx));
            }
        }

        v_flex()
            .id("notifications-panel")
            .key_context("NotificationsPanel menu")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(Self::clear_events))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .child(
                ToolWindowHeader::new("notifications-header")
                    .title("Notifications")
                    .action(tool_window_actions(cx.entity_id(), cx)),
            )
            .child(if is_empty {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(Label::new("Suggestions, events,").color(Color::Muted))
                    .child(Label::new("and errors will appear here").color(Color::Muted))
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id("notification-list")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .children(rows),
                    )
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx)
                    .into_any_element()
            })
    }
}

impl Focusable for NotificationsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for NotificationsPanel {}

impl Panel for NotificationsPanel {
    fn persistent_name() -> &'static str {
        "Notifications Panel"
    }

    fn panel_key() -> &'static str {
        "NotificationsPanel"
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Right
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Right
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(320.)
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        Some(if NotificationLog::unread_count(self.workspace, cx) > 0 {
            IconName::BellDot
        } else {
            IconName::Bell
        })
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Notifications")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        ToggleFocus.boxed_clone()
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.is_active = active;
        if active {
            NotificationLog::mark_read(self.workspace, cx);
        }
        cx.notify();
    }

    fn activation_priority(&self) -> u32 {
        23
    }
}

#[cfg(test)]
mod tests;
