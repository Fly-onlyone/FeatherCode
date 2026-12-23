//! The lock that JetBrains IDEs show in the status bar while the file of the active tab cannot
//! be edited.

use gpui::Subscription;
use language::Capability;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    HideStatusItem, StatusItemView,
    item::{ItemEvent, ItemHandle},
};

#[derive(Default)]
pub struct ReadOnlyIndicator {
    active_item: Option<Box<dyn ItemHandle>>,
    _active_item_events: Option<Subscription>,
}

impl ReadOnlyIndicator {
    fn make_editable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = &self.active_item
            && item.capability(cx) == Capability::Read
        {
            item.toggle_read_only(window, cx);
            cx.notify();
        }
    }
}

impl Render for ReadOnlyIndicator {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(capability) = self
            .active_item
            .as_ref()
            .map(|item| item.capability(cx))
            .filter(|capability| !capability.editable())
        else {
            return div();
        };
        // A file that the source of the project marks as read-only stays so.
        let can_unlock = capability == Capability::Read;
        div().child(
            IconButton::new("read-only-lock", IconName::Lock)
                .icon_size(IconSize::Small)
                .tab_index(0isize)
                .aria_label("Read-only file")
                .disabled(!can_unlock)
                .tooltip(Tooltip::text(if can_unlock {
                    "Read-only. Click to make the file editable"
                } else {
                    "Read-only"
                }))
                .on_click(cx.listener(|this, _, window, cx| this.make_editable(window, cx))),
        )
    }
}

impl StatusItemView for ReadOnlyIndicator {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_item = active_pane_item.map(|item| item.boxed_clone());
        self._active_item_events = active_pane_item.map(|item| {
            let this = cx.entity().downgrade();
            item.subscribe_to_item_events(
                window,
                cx,
                Box::new(move |event, _, cx| {
                    if let ItemEvent::UpdateTab = event {
                        this.update(cx, |_, cx| cx.notify()).log_err();
                    }
                }),
            )
        });
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}
