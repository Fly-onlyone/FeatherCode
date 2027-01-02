//! Feather: writes to the log when the window that the user works in no longer draws. The hang
//! detection only knows the tasks of the main thread, so such a window leaves no trace there.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{AnyWindowHandle, App, AsyncApp};

const LOOK_INTERVAL: Duration = Duration::from_secs(10);
const FRAME_LIMIT: Duration = Duration::from_secs(5);

pub(super) fn start(cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut is_still = false;
        loop {
            cx.background_executor().timer(LOOK_INTERVAL).await;
            let Some(window) = cx.update(|cx| cx.active_window()) else {
                continue;
            };
            match draws(window, cx).await {
                Some(true) if is_still => {
                    is_still = false;
                    log::warn!("the window in front draws again");
                }
                Some(false) if !is_still => {
                    is_still = true;
                    report(window, cx);
                }
                _ => {}
            }
        }
    })
    .detach();
}

/// A minimized window still counts as active while no other one takes its place.
fn has_to_draw(window: AnyWindowHandle, cx: &mut AsyncApp) -> bool {
    window
        .update(cx, |_, window, _| {
            window.is_window_active() && window.visibility().is_visible()
        })
        .unwrap_or(false)
}

/// `None` when the window does not have to draw, or went away or to the back meanwhile.
async fn draws(window: AnyWindowHandle, cx: &mut AsyncApp) -> Option<bool> {
    if !has_to_draw(window, cx) {
        return None;
    }
    let has_drawn = Rc::new(Cell::new(false));
    window
        .update(cx, {
            let has_drawn = has_drawn.clone();
            move |_, window, _| window.on_next_frame(move |_, _| has_drawn.set(true))
        })
        .ok()?;
    cx.background_executor().timer(FRAME_LIMIT).await;
    has_to_draw(window, cx).then(|| has_drawn.get())
}

fn report(window: AnyWindowHandle, cx: &mut AsyncApp) {
    let state = window.update(cx, |_, window, cx| {
        let state = format!(
            "{:?}, {:?}, focus: {}",
            window.visibility(),
            window.window_bounds(),
            window.focused(cx).is_some()
        );
        // What GPUI believes and what Windows knows can differ.
        #[cfg(windows)]
        let state = format!("{state}, {:?}", feather_efficiency::window_state(window));
        state
    });
    log::error!(
        "the window in front has not drawn for {} seconds, while the main thread works: {state:?}",
        FRAME_LIMIT.as_secs()
    );
}

#[cfg(test)]
mod tests {
    use gpui::{Empty, TestAppContext, VisualTestContext, WindowVisibility};

    use super::*;

    #[gpui::test]
    async fn test_a_window_without_frames_is_noticed(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Empty);
        let handle = AnyWindowHandle::from(window);
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();

        let drawn = cx.spawn(async move |mut cx| draws(handle, &mut cx).await);
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.executor().advance_clock(FRAME_LIMIT);
        assert_eq!(drawn.await, Some(true));

        let still = cx.spawn(async move |mut cx| draws(handle, &mut cx).await);
        cx.run_until_parked();
        cx.executor().advance_clock(FRAME_LIMIT);
        assert_eq!(still.await, Some(false));

        VisualTestContext::from_window(handle, cx)
            .simulate_visibility_change(WindowVisibility::Hidden);
        let hidden = cx.spawn(async move |mut cx| draws(handle, &mut cx).await);
        assert_eq!(hidden.await, None);
    }
}
