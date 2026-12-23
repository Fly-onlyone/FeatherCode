use gpui::{App, Pixels, Window};

#[cfg(target_os = "windows")]
use crate::Metrics;

pub const MACOS_SDK_26_OR_LATER: bool = cfg!(macos_sdk_26_or_later);

// Use pixels here instead of a rem-based size because the macOS traffic
// lights are a static size, and don't scale with the rest of the UI.
//
// Magic number: There is one extra pixel of padding on the left side due to
// the 1px border around the window on macOS apps.
pub const TRAFFIC_LIGHT_PADDING: f32 = if MACOS_SDK_26_OR_LATER { 78. } else { 71. };

/// Returns the platform-appropriate title bar height.
///
/// Feather: on Windows, this returns the height of the main toolbar of a JetBrains IDE.
/// On other platforms, it scales with the window's rem size (1.75x) with a minimum of 34px.
#[cfg(not(target_os = "windows"))]
pub fn platform_title_bar_height(window: &Window, _cx: &App) -> Pixels {
    (1.75 * window.rem_size()).max(gpui::px(34.))
}

#[cfg(target_os = "windows")]
pub fn platform_title_bar_height(window: &Window, cx: &App) -> Pixels {
    // The caption buttons take their place from the hitboxes that the title bar draws, so Windows
    // needs no fixed height.
    Metrics::get(cx)
        .toolbar_height
        .rems()
        .to_pixels(window.rem_size())
}
