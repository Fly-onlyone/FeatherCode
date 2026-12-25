//! Feather: the right-click menu of a picture.

use gpui::{
    AnyElement, Context, DismissEvent, Entity, Focusable as _, MouseDownEvent, Pixels, Point,
    Subscription, Window, anchored, deferred,
};
use ui::{ContextMenu, prelude::*};
use zed_actions::feather_backdrop::{SetBackgroundImageTo, is_picture};

use crate::ImageView;

pub(crate) struct DeployedMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

impl ImageView {
    pub(crate) fn deploy_menu(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.project.read(cx).is_local() {
            return;
        }
        let Some(path) = self
            .image_item
            .read(cx)
            .abs_path(cx)
            .filter(|path| is_picture(path))
        else {
            return;
        };
        let focus_handle = self.focus_handle.clone();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            menu.context(focus_handle).action(
                "Set Background Image",
                Box::new(SetBackgroundImageTo { path }),
            )
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
                let had_focus = this
                    .menu
                    .take()
                    .is_some_and(|menu| menu.menu.focus_handle(cx).contains_focused(window, cx));
                if had_focus {
                    window.focus(&this.focus_handle, cx);
                }
                cx.notify();
            });
        self.menu = Some(DeployedMenu {
            menu,
            position: event.position,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub(crate) fn render_menu(&self) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(menu.position)
                    .snap_to_window()
                    .child(menu.menu.clone()),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}
