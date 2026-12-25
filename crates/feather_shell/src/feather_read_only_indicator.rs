//! The lock that JetBrains IDEs show in the status bar while the file of the active tab cannot
//! be edited.

use editor::Editor;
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
        // A preview of one file shows the mark of that file.
        let active_item = active_pane_item.map(|item| match item.act_as_one_file::<Editor>(cx) {
            Some(editor) => Box::new(editor) as Box<dyn ItemHandle>,
            None => item.boxed_clone(),
        });
        self._active_item_events = active_item.as_ref().map(|item| {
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
        self.active_item = active_item;
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use language::Buffer;
    use project::Project;
    use workspace::{AppState, MultiWorkspace, item::test::TestItem};

    #[gpui::test]
    async fn test_preview_shows_the_mark_of_its_file(cx: &mut TestAppContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            app_state
        });
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (_multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let buffer = cx.new(|cx| Buffer::local("text", cx));
        buffer.update(cx, |buffer, cx| buffer.set_capability(Capability::Read, cx));
        let editor =
            cx.update(|window, cx| cx.new(|cx| Editor::for_buffer(buffer, None, window, cx)));
        let preview = cx.new(|cx| {
            let mut item = TestItem::new(cx);
            item.acts_as = Some(editor.clone().into_any());
            item
        });
        let indicator = cx.new(|_| ReadOnlyIndicator::default());

        indicator.update_in(cx, |indicator, window, cx| {
            indicator.set_active_pane_item(Some(&preview), window, cx);
            let capability = indicator
                .active_item
                .as_ref()
                .map(|item| item.capability(cx));
            assert_eq!(capability, Some(Capability::Read));
        });
    }
}
