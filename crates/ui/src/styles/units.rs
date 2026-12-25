use gpui::{Length, Pixels, Rems, Window, rems};

/// The base size of a rem, in pixels.
pub const BASE_REM_SIZE_IN_PX: f32 = 16.;

/// Returns a rem value derived from the provided pixel value and the base rem size (16px).
///
/// This can be used to compute rem values relative to pixel sizes, without
/// needing to hard-code the rem value.
///
/// For instance, instead of writing `rems(0.875)` you can write `rems_from_px(14_f32)`
#[inline(always)]
pub fn rems_from_px(px: impl Into<f32>) -> Rems {
    rems(px.into() / BASE_REM_SIZE_IN_PX)
}

/// Returns a [`Length`] corresponding to the specified percentage of the viewport's width.
///
/// `percent` should be a value between `0.0` and `1.0`.
pub fn vw(percent: f32, window: &mut Window) -> Length {
    Length::from(window.viewport_size().width * percent)
}

/// Returns a [`Length`] corresponding to the specified percentage of the viewport's height.
///
/// `percent` should be a value between `0.0` and `1.0`.
pub fn vh(percent: f32, window: &mut Window) -> Length {
    Length::from(window.viewport_size().height * percent)
}

/// Feather: the tallest that a dialog may get, so that its buttons stay inside a small window.
///
/// The modal layer puts a dialog 5 rems below the top of the window. One more rem stays free
/// below it.
pub fn modal_max_height(window: &Window) -> Length {
    Length::from(modal_room_height(window))
}

/// Feather: [`modal_max_height`] in pixels, for a popup that shares it out among its parts.
pub fn modal_room_height(window: &Window) -> Pixels {
    let rem_size = window.rem_size();
    (window.viewport_size().height - rem_size * 6.).max(rem_size * 10.)
}

/// Feather: the widest that a popup or dialog may get, so that it stays inside the window. A
/// large zoom makes a window narrow in rems. Pickers limit themselves to the same share.
pub fn modal_max_width(window: &Window) -> Length {
    Length::from(window.viewport_size().width * 0.95)
}
