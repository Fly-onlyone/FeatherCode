use gpui::{Pixels, px};
use settings::{IntoGpui, RegisterSetting, Settings};
use workspace::dock::DockPosition;

#[derive(Clone, Debug, RegisterSetting)]
pub(crate) struct BookmarksPanelSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub default_width: Pixels,
    pub default_height: Pixels,
    /// Whether the line bookmarks of a file are shown together below it.
    pub group_line_bookmarks: bool,
}

impl Settings for BookmarksPanelSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let panel = content.bookmarks_panel.clone().unwrap_or_default();
        Self {
            button: panel.button.unwrap_or(true),
            dock: match panel.dock {
                Some(settings::DockPosition::Right) => DockPosition::Right,
                Some(settings::DockPosition::Bottom) => DockPosition::Bottom,
                Some(settings::DockPosition::Left) | None => DockPosition::Left,
            },
            default_width: panel.default_width.map_or(px(300.), IntoGpui::into_gpui),
            default_height: panel.default_height.map_or(px(300.), IntoGpui::into_gpui),
            group_line_bookmarks: panel.group_line_bookmarks.unwrap_or(true),
        }
    }
}
