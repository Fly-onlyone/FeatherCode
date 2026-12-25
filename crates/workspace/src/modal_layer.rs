use gpui::{
    AnyView, App, DismissEvent, Entity, EventEmitter, FocusHandle, Global, KeystrokeEvent,
    ManagedView, MouseButton, Point, Subscription, WeakFocusHandle, anchored,
};
use ui::prelude::*;

#[derive(Debug)]
pub enum DismissDecision {
    Dismiss(bool),
    Pending,
}

// A modal that hosts a picker forwards its own focus handle to the inner picker,
// so the modal layer recognizes a reopenable picker by focus identity rather than
// requiring each modal wrapper to implement its own opt-in.
#[derive(Default)]
struct ReopenablePickerRegistry {
    handles: Vec<WeakFocusHandle>,
}

impl Global for ReopenablePickerRegistry {}

pub fn register_reopenable_picker(focus_handle: &FocusHandle, cx: &mut App) {
    let registry = cx.default_global::<ReopenablePickerRegistry>();
    registry.handles.retain(|handle| handle.upgrade().is_some());
    if !registry.handles.iter().any(|handle| handle == focus_handle) {
        registry.handles.push(focus_handle.downgrade());
    }
}

pub fn deregister_reopenable_picker(focus_handle: &FocusHandle, cx: &mut App) {
    let registry = cx.default_global::<ReopenablePickerRegistry>();
    registry
        .handles
        .retain(|handle| handle.upgrade().is_some() && handle != focus_handle);
}

fn focus_handle_is_reopenable(focus_handle: &FocusHandle, cx: &App) -> bool {
    cx.try_global::<ReopenablePickerRegistry>()
        .is_some_and(|registry| {
            registry
                .handles
                .iter()
                .filter_map(|handle| handle.upgrade())
                .any(|handle| &handle == focus_handle)
        })
}

pub trait ModalView: ManagedView {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) -> DismissDecision {
        DismissDecision::Dismiss(true)
    }

    fn fade_out_background(&self) -> bool {
        false
    }

    /// Feather: where the top left corner of the modal goes in the window, such as below the
    /// caret. Without one it is centered near the top.
    fn anchor_position(&self) -> Option<Point<Pixels>> {
        None
    }
}

trait ModalViewHandle {
    fn on_before_dismiss(&mut self, window: &mut Window, cx: &mut App) -> DismissDecision;
    fn view(&self) -> AnyView;
    fn focus_handle(&self, cx: &App) -> FocusHandle;
    fn subscribe_dismiss(&self, window: &mut Window, cx: &mut Context<ModalLayer>) -> Subscription;
    fn fade_out_background(&self, cx: &mut App) -> bool;
    fn anchor_position(&self, cx: &App) -> Option<Point<Pixels>>;
}

impl<V: ModalView> ModalViewHandle for Entity<V> {
    fn on_before_dismiss(&mut self, window: &mut Window, cx: &mut App) -> DismissDecision {
        self.update(cx, |this, cx| this.on_before_dismiss(window, cx))
    }

    fn view(&self) -> AnyView {
        self.clone().into()
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }

    fn subscribe_dismiss(&self, window: &mut Window, cx: &mut Context<ModalLayer>) -> Subscription {
        cx.subscribe_in(self, window, |this, _, _: &DismissEvent, window, cx| {
            this.hide_modal(window, cx);
        })
    }

    fn fade_out_background(&self, cx: &mut App) -> bool {
        self.read(cx).fade_out_background()
    }

    fn anchor_position(&self, cx: &App) -> Option<Point<Pixels>> {
        self.read(cx).anchor_position()
    }
}

pub struct ActiveModal {
    modal: Box<dyn ModalViewHandle>,
    _subscriptions: [Subscription; 3],
    previous_focus_handle: Option<FocusHandle>,
    focus_handle: FocusHandle,
}

pub struct ModalLayer {
    active_modal: Option<ActiveModal>,
    // Kept alive (hidden) rather than dropped on dismissal so `ReopenLastPicker`
    // can reveal it again with its exact prior state. Left intact across
    // non-reopenable modals (e.g. the command palette), which may trigger the reopen.
    stashed_modal: Option<Box<dyn ModalViewHandle>>,
    // Set when a reveal was requested while another modal was still active (e.g. one
    // that is dismissed only after the reopen action fires). The reveal then happens
    // once that modal closes, so it doesn't matter whether the triggering modal is
    // dismissed before or after the action dispatches.
    reveal_stash_when_free: bool,
    dismiss_on_focus_lost: bool,
}

pub(crate) struct ModalOpenedEvent;

impl EventEmitter<ModalOpenedEvent> for ModalLayer {}

impl Default for ModalLayer {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalLayer {
    pub fn new() -> Self {
        Self {
            active_modal: None,
            stashed_modal: None,
            reveal_stash_when_free: false,
            dismiss_on_focus_lost: false,
        }
    }

    /// Toggles a modal of type `V`. If a modal of the same type is currently active,
    /// it will be hidden. If a different modal is active, it will be replaced with the new one.
    /// If no modal is active, the new modal will be shown.
    ///
    /// If closing the current modal fails (e.g., due to `on_before_dismiss` returning
    /// `DismissDecision::Dismiss(false)` or `DismissDecision::Pending`), the new modal
    /// will not be shown.
    pub fn toggle_modal<V, B>(&mut self, window: &mut Window, cx: &mut Context<Self>, build_view: B)
    where
        V: ModalView,
        B: FnOnce(&mut Window, &mut Context<V>) -> V,
    {
        // Opening a modal explicitly supersedes any reveal that was waiting for the
        // layer to become free.
        self.reveal_stash_when_free = false;
        let mut previous_focus_handle = window.focused(cx);
        if let Some(active_modal) = &self.active_modal {
            let should_close = active_modal.modal.view().downcast::<V>().is_ok();
            previous_focus_handle = active_modal.previous_focus_handle.clone();
            let did_close = self.hide_modal(window, cx);
            if should_close || !did_close {
                return;
            }
        }
        let new_modal = cx.new(|cx| build_view(window, cx));
        self.show_modal(Box::new(new_modal), previous_focus_handle, window, cx);
        cx.emit(ModalOpenedEvent);
    }

    /// Shows a modal and sets up subscriptions for dismiss events and focus tracking.
    /// The modal is automatically focused after being shown.
    fn show_modal(
        &mut self,
        modal: Box<dyn ModalViewHandle>,
        previous_focus_handle: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_handle = cx.focus_handle();
        let modal_focus_handle = modal.focus_handle(cx);
        let dismiss_subscription = modal.subscribe_dismiss(window, cx);
        let window_handle = window.window_handle();
        self.active_modal = Some(ActiveModal {
            modal,
            _subscriptions: [
                dismiss_subscription,
                cx.on_focus_out(&focus_handle, window, |this, _event, window, cx| {
                    if this.dismiss_on_focus_lost {
                        this.hide_modal(window, cx);
                    }
                }),
                cx.observe_keystrokes(move |this, event, window, cx| {
                    if window.window_handle() == window_handle {
                        this.keep_focus_inside(event, window, cx);
                    }
                }),
            ],
            previous_focus_handle,
            focus_handle,
        });
        // Feather: a menu that opened the modal closes right after this. It gives the focus back to
        // its view when it still has it, and would take it from the modal.
        window.focus(&modal_focus_handle, cx);
        cx.defer_in(window, move |_, window, cx| {
            window.focus(&modal_focus_handle, cx);
        });
        cx.notify();
    }

    /// Feather: Tab on the last control of a modal goes on at its first one. GPUI walks through the
    /// controls of the whole window, so the focus would end up behind the modal, where its keys no
    /// longer work.
    fn keep_focus_inside(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_modal) = &self.active_modal else {
            return;
        };
        let backwards = match event.keystroke.key.as_str() {
            "tab" => event.keystroke.modifiers.shift,
            "up" => true,
            "down" => false,
            _ => return,
        };
        let focus_handle = &active_modal.focus_handle;
        if !focus_handle.is_rendered(window) || focus_handle.contains_focused(window, cx) {
            return;
        }
        let mut visited = Vec::new();
        while let Some(focused) = window.focused(cx)
            && !visited.contains(&focused)
        {
            visited.push(focused);
            if backwards {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            if focus_handle.contains_focused(window, cx) {
                return;
            }
        }
        window.focus(&active_modal.modal.focus_handle(cx), cx);
    }

    /// Reveals the most recently stashed reopenable modal, if any. Returns whether
    /// a modal was revealed.
    pub fn reveal_stashed_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.stashed_modal.is_none() {
            return false;
        }
        if self.active_modal.is_some() {
            // Another modal is still closing (e.g. one that dismisses only after this
            // action fires). Reveal once it is gone; see `hide_modal`.
            self.reveal_stash_when_free = true;
            return false;
        }
        let Some(modal) = self.stashed_modal.take() else {
            return false;
        };
        let previous_focus_handle = window.focused(cx);
        self.show_modal(modal, previous_focus_handle, window, cx);
        cx.emit(ModalOpenedEvent);
        true
    }

    /// Attempts to hide the currently active modal.
    ///
    /// The modal's `on_before_dismiss` method is called to determine if dismissal should proceed.
    /// If dismissal is allowed, the modal is removed and focus is restored to the previously
    /// focused element.
    ///
    /// Returns `true` if the modal was successfully hidden, `false` otherwise.
    pub fn hide_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(active_modal) = self.active_modal.as_mut() else {
            self.dismiss_on_focus_lost = false;
            return false;
        };

        match active_modal.modal.on_before_dismiss(window, cx) {
            DismissDecision::Dismiss(should_dismiss) => {
                if !should_dismiss {
                    self.dismiss_on_focus_lost = !should_dismiss;
                    return false;
                }
            }
            DismissDecision::Pending => {
                self.dismiss_on_focus_lost = false;
                return false;
            }
        }

        if let Some(active_modal) = self.active_modal.take() {
            let reopenable = focus_handle_is_reopenable(&active_modal.modal.focus_handle(cx), cx);
            if let Some(previous_focus) = active_modal.previous_focus_handle
                && active_modal.focus_handle.contains_focused(window, cx)
            {
                previous_focus.focus(window, cx);
            }
            if reopenable {
                self.stashed_modal = Some(active_modal.modal);
            }
            cx.notify();
        }
        self.dismiss_on_focus_lost = false;
        // A reveal was requested while this modal was still active; now that the layer
        // is free, honor it.
        if self.reveal_stash_when_free && self.active_modal.is_none() {
            self.reveal_stash_when_free = false;
            self.reveal_stashed_modal(window, cx);
        }
        true
    }

    /// Returns the currently active modal if it is of type `V`.
    pub fn active_modal<V>(&self) -> Option<Entity<V>>
    where
        V: 'static,
    {
        let active_modal = self.active_modal.as_ref()?;
        active_modal.modal.view().downcast::<V>().ok()
    }

    pub fn has_active_modal(&self) -> bool {
        self.active_modal.is_some()
    }
}

impl Render for ModalLayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(active_modal) = &self.active_modal else {
            return div().into_any_element();
        };
        let modal = h_flex()
            // Feather: this frame is as wide as the modal asks for, also when the modal limits
            // itself to less with a maximum.
            .justify_center()
            // Feather: a modal that is taller than the room leaves it at the bottom only, so that
            // its title stays in the window.
            .items_start()
            // Feather: also a dialog that asks for a fixed width in rems stays inside the window.
            // This covers those that set no maximum of their own.
            .max_w(ui::modal_max_width(window))
            .occlude()
            .child(active_modal.modal.view())
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            });
        // Feather: a modal about the caret stays there, inside the window.
        let position = active_modal.modal.anchor_position(cx);

        div()
            .absolute()
            .size_full()
            .inset_0()
            .occlude()
            .when(active_modal.modal.fade_out_background(cx), |this| {
                let mut background = cx.theme().colors().elevated_surface_background;
                background.fade_out(0.2);
                this.bg(background)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.hide_modal(window, cx);
                }),
            )
            .child(
                v_flex()
                    .h(px(0.0))
                    .items_center()
                    .track_focus(&active_modal.focus_handle)
                    .map(|this| match position {
                        Some(position) => this.child(
                            anchored()
                                .position(position)
                                .snap_to_window_with_margin(px(8.))
                                .child(modal),
                        ),
                        None => this.top_20().child(modal),
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Focusable, KeyBinding, TestAppContext, size};

    use super::*;

    struct WideModal {
        focus_handle: FocusHandle,
    }

    impl Render for WideModal {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .debug_selector(|| "wide-modal".into())
                .track_focus(&self.focus_handle)
                .w(rems(64.))
                .max_w(ui::vw(0.95, window))
                .h_10()
        }
    }

    impl Focusable for WideModal {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl EventEmitter<DismissEvent> for WideModal {}
    impl ModalView for WideModal {}

    struct FixedModal {
        focus_handle: FocusHandle,
    }

    impl Render for FixedModal {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .debug_selector(|| "fixed-modal".into())
                .track_focus(&self.focus_handle)
                .w(rems(64.))
                .h_10()
        }
    }

    impl Focusable for FixedModal {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl EventEmitter<DismissEvent> for FixedModal {}
    impl ModalView for FixedModal {}

    struct ModalWithControls {
        focus_handle: FocusHandle,
        controls: [FocusHandle; 2],
    }

    impl Render for ModalWithControls {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .track_focus(&self.focus_handle)
                .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
                .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
                .children(
                    self.controls
                        .iter()
                        .map(|control| div().size_4().track_focus(control)),
                )
        }
    }

    impl Focusable for ModalWithControls {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl EventEmitter<DismissEvent> for ModalWithControls {}
    impl ModalView for ModalWithControls {}

    struct WindowWithControls {
        controls: [FocusHandle; 2],
        layer: Entity<ModalLayer>,
    }

    impl Render for WindowWithControls {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .children(
                    self.controls
                        .iter()
                        .map(|control| div().size_4().track_focus(control)),
                )
                .child(self.layer.clone())
        }
    }

    #[gpui::test]
    fn test_feather_tab_stays_inside_the_modal(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.bind_keys([
                KeyBinding::new("tab", menu::SelectNext, None),
                KeyBinding::new("shift-tab", menu::SelectPrevious, None),
            ])
        });
        let (view, cx) = cx.add_window_view(|_, cx| WindowWithControls {
            controls: [
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ],
            layer: cx.new(|_| ModalLayer::new()),
        });
        let controls = cx.update(|_, cx| {
            [
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ]
        });
        let layer = view.read_with(cx, |view, _| view.layer.clone());
        layer.update_in(cx, |layer, window, cx| {
            let controls = controls.clone();
            layer.toggle_modal(window, cx, |_, cx| ModalWithControls {
                focus_handle: cx.focus_handle(),
                controls,
            });
        });
        cx.run_until_parked();
        let [first, last] = &controls;
        cx.update(|window, cx| last.focus(window, cx));
        cx.run_until_parked();

        cx.simulate_keystrokes("tab");
        cx.update(|window, _| assert!(first.is_focused(window)));
        cx.simulate_keystrokes("shift-tab");
        cx.update(|window, _| assert!(last.is_focused(window)));
        cx.simulate_keystrokes("shift-tab");
        cx.update(|window, _| assert!(first.is_focused(window)));
    }

    #[gpui::test]
    fn test_feather_modal_wider_than_the_window_stays_inside_it(cx: &mut TestAppContext) {
        let (layer, cx) = cx.add_window_view(|_, _| ModalLayer::new());
        cx.simulate_resize(size(px(800.), px(600.)));
        layer.update_in(cx, |layer, window, cx| {
            layer.toggle_modal(window, cx, |_, cx| FixedModal {
                focus_handle: cx.focus_handle(),
            });
        });
        cx.run_until_parked();

        let bounds = cx
            .debug_bounds("fixed-modal")
            .expect("the modal is painted");
        assert!(bounds.left() >= px(0.), "{bounds:?}");
        assert!(bounds.right() <= px(800.), "{bounds:?}");
    }

    #[gpui::test]
    fn test_feather_modal_narrower_than_it_asks_for_is_centered(cx: &mut TestAppContext) {
        let (layer, cx) = cx.add_window_view(|_, _| ModalLayer::new());
        cx.simulate_resize(size(px(1024.), px(768.)));
        layer.update_in(cx, |layer, window, cx| {
            layer.toggle_modal(window, cx, |_, cx| WideModal {
                focus_handle: cx.focus_handle(),
            });
        });
        cx.run_until_parked();

        let bounds = cx.debug_bounds("wide-modal").expect("the modal is painted");
        assert!(bounds.size.width < px(1024.));
        let right_margin = px(1024.) - bounds.right();
        assert!(
            (bounds.left() - right_margin).abs() <= px(1.),
            "{:?} at the left and {right_margin:?} at the right",
            bounds.left()
        );
    }
}
