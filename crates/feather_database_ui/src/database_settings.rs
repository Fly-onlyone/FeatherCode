use gpui::{Pixels, px};
use settings::{IntoGpui, RegisterSetting, Settings};
use workspace::dock::DockPosition;

#[derive(Clone, Debug, RegisterSetting)]
pub(crate) struct DatabaseSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub results_button: bool,
    pub results_dock: DockPosition,
    pub default_width: Pixels,
    pub default_height: Pixels,
    pub row_limit: usize,
}

impl Settings for DatabaseSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let database = content.database.clone().unwrap_or_default();
        let position = |dock: Option<settings::DockPosition>, default| match dock {
            Some(settings::DockPosition::Left) => DockPosition::Left,
            Some(settings::DockPosition::Right) => DockPosition::Right,
            Some(settings::DockPosition::Bottom) => DockPosition::Bottom,
            None => default,
        };
        Self {
            button: database.button.unwrap_or(true),
            dock: position(database.dock, DockPosition::Right),
            results_button: database.results_button.unwrap_or(true),
            results_dock: position(database.results_dock, DockPosition::Bottom),
            default_width: database.default_width.map_or(px(320.), IntoGpui::into_gpui),
            default_height: database
                .default_height
                .map_or(px(320.), IntoGpui::into_gpui),
            row_limit: database.row_limit.unwrap_or(500).max(1),
        }
    }
}

pub(crate) fn content_position(position: DockPosition) -> settings::DockPosition {
    match position {
        DockPosition::Left => settings::DockPosition::Left,
        DockPosition::Bottom => settings::DockPosition::Bottom,
        DockPosition::Right => settings::DockPosition::Right,
    }
}
