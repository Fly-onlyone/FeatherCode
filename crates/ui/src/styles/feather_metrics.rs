use gpui::{App, Pixels, Rems, px};
use theme::UiDensity;

use crate::rems_from_px;

/// A length of the interface in pixels at the usual font size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measure(f32);

impl Measure {
    /// Grows with the font size of the interface. This is what an element should use.
    pub fn rems(self) -> Rems {
        rems_from_px(self.0)
    }

    /// Stays the same at every font size, for a drag handle or a line.
    pub fn pixels(self) -> Pixels {
        px(self.0)
    }
}

/// The measures of a JetBrains IDE with the New UI, read from the source of IntelliJ IDEA
/// 2026.3.2. A width or a height is that of the visible part, without the room for a focus ring.
#[derive(Debug)]
pub struct Metrics {
    pub toolbar_height: Measure,
    /// The square that a button of the main toolbar fills under the pointer.
    pub toolbar_button: Measure,
    pub toolbar_icon: Measure,
    pub toolbar_gap: Measure,
    pub stripe_width: Measure,
    /// From one button of a tool window stripe to the next.
    pub stripe_step: Measure,
    pub stripe_button: Measure,
    pub stripe_icon: Measure,
    pub header_height: Measure,
    pub header_inset: Measure,
    pub header_button: Measure,
    pub panel_toolbar_inset_x: Measure,
    pub panel_toolbar_inset_y: Measure,
    pub tab_height: Measure,
    pub tab_inset: Measure,
    pub tab_gap: Measure,
    pub tab_underline: Measure,
    pub status_bar_height: Measure,
    pub status_bar_inset: Measure,
    pub status_item_inset: Measure,
    /// A row of a tree, a list or a popup.
    pub row_height: Measure,
    pub tree_inset: Measure,
    pub tree_indent: Measure,
    pub row_icon_gap: Measure,
    /// From the edge of a popup to the marked row, and from there to its text.
    pub popup_inset: Measure,
    pub popup_row_radius: Measure,
    pub menu_separator_height: Measure,
    pub search_tab_height: Measure,
    /// Text fields, dropdowns and the buttons of a dialog.
    pub control_height: Measure,
    pub control_inset: Measure,
    pub button_inset: Measure,
    pub button_width: Measure,
    pub dialog_inset_x: Measure,
    pub dialog_inset_y: Measure,
    pub dialog_row_gap: Measure,
    pub dialog_group_gap: Measure,
    pub dialog_group_indent: Measure,
    pub dialog_label_gap: Measure,
    pub dialog_column_gap: Measure,
    pub dialog_button_gap: Measure,
    pub log_row_height: Measure,
    pub commit_message_inset_x: Measure,
    pub commit_message_inset_y: Measure,
}

const DEFAULT: Metrics = Metrics {
    toolbar_height: Measure(40.),
    toolbar_button: Measure(30.),
    toolbar_icon: Measure(20.),
    toolbar_gap: Measure(10.),
    stripe_width: Measure(37.),
    stripe_step: Measure(40.),
    stripe_button: Measure(30.),
    stripe_icon: Measure(20.),
    header_height: Measure(41.),
    header_inset: Measure(12.),
    header_button: Measure(22.),
    panel_toolbar_inset_x: Measure(7.),
    panel_toolbar_inset_y: Measure(5.),
    tab_height: Measure(40.),
    tab_inset: Measure(12.),
    tab_gap: Measure(4.),
    tab_underline: Measure(4.),
    status_bar_height: Measure(28.),
    status_bar_inset: Measure(10.),
    status_item_inset: Measure(8.),
    row_height: Measure(24.),
    tree_inset: Measure(12.),
    tree_indent: Measure(18.),
    row_icon_gap: Measure(5.),
    popup_inset: Measure(8.),
    popup_row_radius: Measure(4.),
    menu_separator_height: Measure(9.),
    search_tab_height: Measure(40.),
    control_height: Measure(28.),
    control_inset: Measure(9.),
    button_inset: Measure(14.),
    button_width: Measure(72.),
    dialog_inset_x: Measure(12.),
    dialog_inset_y: Measure(10.),
    dialog_row_gap: Measure(6.),
    dialog_group_gap: Measure(20.),
    dialog_group_indent: Measure(24.),
    dialog_label_gap: Measure(6.),
    dialog_column_gap: Measure(16.),
    dialog_button_gap: Measure(12.),
    log_row_height: Measure(26.),
    commit_message_inset_x: Measure(14.),
    commit_message_inset_y: Measure(6.),
};

const COMPACT: Metrics = Metrics {
    toolbar_height: Measure(32.),
    toolbar_button: Measure(26.),
    toolbar_icon: Measure(16.),
    toolbar_gap: Measure(8.),
    stripe_width: Measure(32.),
    stripe_step: Measure(32.),
    stripe_button: Measure(24.),
    stripe_icon: Measure(16.),
    header_height: Measure(31.),
    panel_toolbar_inset_x: Measure(4.),
    panel_toolbar_inset_y: Measure(2.),
    tab_height: Measure(32.),
    tab_inset: Measure(8.),
    tab_underline: Measure(3.),
    status_bar_height: Measure(22.),
    row_height: Measure(22.),
    tree_inset: Measure(8.),
    search_tab_height: Measure(36.),
    control_height: Measure(24.),
    log_row_height: Measure(24.),
    commit_message_inset_x: Measure(8.),
    commit_message_inset_y: Measure(4.),
    ..DEFAULT
};

impl Metrics {
    pub fn get(cx: &App) -> &'static Self {
        Self::of(theme::theme_settings(cx).ui_density(cx))
    }

    fn of(density: UiDensity) -> &'static Self {
        match density {
            UiDensity::Compact => &COMPACT,
            UiDensity::Default | UiDensity::Comfortable => &DEFAULT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compact_is_never_larger() {
        for (compact, default) in [
            (COMPACT.toolbar_height, DEFAULT.toolbar_height),
            (COMPACT.stripe_width, DEFAULT.stripe_width),
            (COMPACT.header_height, DEFAULT.header_height),
            (COMPACT.tab_height, DEFAULT.tab_height),
            (COMPACT.status_bar_height, DEFAULT.status_bar_height),
            (COMPACT.row_height, DEFAULT.row_height),
            (COMPACT.control_height, DEFAULT.control_height),
            (COMPACT.log_row_height, DEFAULT.log_row_height),
        ] {
            assert!(compact.0 < default.0);
        }
        assert_eq!(Metrics::of(UiDensity::Compact).row_height, Measure(22.));
        assert_eq!(Metrics::of(UiDensity::Default).row_height, Measure(24.));
    }
}
